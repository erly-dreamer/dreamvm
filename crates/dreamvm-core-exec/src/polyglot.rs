//! Scheduler execution glue for DREAM polyglot Rust process homes and cross-language
//! activations (`AsyncFutureHome`, `ServiceHome`, `FiberHome`, and `ThreadHome`),
//! demand-driven `RecvDemand` mailbox access, shard-owned `CallWait` `$gen_call` routing,
//! and the unified `ColdSuspendedState::caller_frames` activation stack.

use core::task::Poll;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_core_actor::{
    Actor, AsyncDriverCommand, AsyncFunOutcome, BeamHome, BoundaryKind, BoundaryOutcome,
    CallDeadline, CallWaitSink, CaughtBeamException, ColdSuspendedState, DescheduleReason,
    DetachedTerm, ExecutionHome, FiberCtx, FiberStep, FlightKind, FlightRing, HomeTag,
    LocalTimerWheel, OutboundMsg, ParkedActivation, ParkedNativeActivation, PidSlotDirectory,
    ProcessEffect, SentTo, ServiceTurnStep, TerminateReport, ThreadOutboundEffect, TurnOutcome,
    XRegFile, alloc_activation_id, alloc_local_ref_on_owner,
    cancel_call_waits_for_activation_in_turn, gate_bits, prepare_call_wait_submission,
    retire_cancelled_call_wait_in_turn, rust_panic_exit_reason,
};
use dreamvm_core_code::{CodeModule, CodeServer, FAULT_UNCAUGHT_EXCEPTION, NUM_F_REGS};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, AtomTable, RawWord, SPACE_YOUNG, TAG_CONS};
use dreamvm_resources::native_panic::CaughtDispatch;

use crate::cluster::{KernelTurnCtx, KernelTurnEvent};
use crate::interp::InterpTurnEnv;

/// Shared scheduler scratch passed into polyglot turn & boundary-resume helpers so
/// resuming a `ParkedBeamActivation` never allocates an 8 KiB `XRegFile` on the stack.
pub struct PolyglotTurnScratch<'a> {
    pub xregs: &'a mut XRegFile,
    pub fregs: &'a mut [f64; NUM_F_REGS],
    pub outbox: &'a mut Vec<OutboundMsg>,
    pub default_young_cap: usize,
    pub default_old_cap: usize,
}

/// Drops `value` inside `CaughtDispatch` + `enter_origin_slot(origin_slot)` + `catch_unwind`
/// so a panicking user `Drop` on a `Future`, closure capture, or RAII guard can never unwind
/// a scheduler worker thread.
pub(crate) fn drop_contained<T>(origin_slot: u16, value: T) {
    let _caught = CaughtDispatch::new();
    let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
    if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(value))) {
        dispose_panic_payload(payload);
    }
}

pub(crate) fn dispose_panic_payload(payload: Box<dyn core::any::Any + Send>) {
    let _caught = CaughtDispatch::new();
    if let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
        core::mem::forget(nested);
    }
}

/// Drives one turn of a Rust execution home on `actor`.
///
/// A Rust panic inside a root native process exits that process with `{rust_panic, Message}`;
/// a Rust panic inside a same-pid native activation (`caller_frames.last()` is `Beam`)
/// unwinds cleanly back to the outer BEAM caller as `error:{rust_panic, Message}`.
#[allow(clippy::too_many_arguments)]
pub fn poll_polyglot_home_turn(
    sched_id: u16,
    actor: &mut Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    self_term_out: &mut Option<DetachedTerm>,
    scratch: &mut PolyglotTurnScratch<'_>,
) -> TurnOutcome {
    if let Some(reason) = actor.take_exit_term() {
        *self_term_out = Some(reason);
        return TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION);
    }
    let origin_slot = dir
        .slot_for_pid(actor.hot.pid)
        .map_or(0, |s| s.native_origin_slot());
    let first_event = events.len();
    let mut direct_sends = Vec::new();
    let mut named_sends = Vec::new();
    let send_traced = (actor.hot.gates & gate_bits::TRACE_SEND_RECV) != 0;
    let caught_guard = CaughtDispatch::new();
    let turn = catch_unwind(AssertUnwindSafe(|| {
        let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        drive_home_turn(
            sched_id,
            actor,
            code_server,
            atoms,
            dir,
            timer_wheel,
            events,
            flight_ring,
            local_ring,
            local_seq,
            now_ns,
            self_term_out,
            send_traced.then_some(&mut direct_sends),
            &mut named_sends,
            scratch,
        )
    }));
    let outcome = turn.unwrap_or_else(|payload| {
        let panic_det = rust_panic_exit_reason(&mut actor.exec.heap, atoms, &*payload);
        dispose_panic_payload(payload);
        cleanup_active_native_home_before_exit(actor, dir, timer_wheel, events);
        let has_beam_caller = actor
            .exec
            .cold_suspended
            .as_deref()
            .and_then(|c| c.caller_frames.last())
            .is_some_and(|f| matches!(f, ParkedActivation::Beam(_)));
        if has_beam_caller {
            return resume_beam_caller_from_native(
                sched_id,
                actor,
                code_server,
                atoms,
                dir,
                timer_wheel,
                events,
                flight_ring,
                local_ring,
                local_seq,
                now_ns,
                self_term_out,
                scratch,
                AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: panic_det,
                    stacktrace: None,
                    error_info_module: None,
                },
            );
        }
        *self_term_out = Some(panic_det);
        TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)
    });
    drop(caught_guard);
    if send_traced {
        trace_home_sends(
            actor,
            atoms,
            dir,
            events,
            first_event,
            direct_sends,
            &named_sends,
        );
    }
    if (actor.hot.gates & gate_bits::SEQ_CAUSAL) != 0 && events.len() > first_event {
        let self_pid = actor.hot.pid;
        for ev in &mut events[first_event..] {
            match ev {
                KernelTurnEvent::Send { target, .. } => {
                    let target_pid = *target;
                    if let Some(hop) = crate::provenance::prepare_causal_hop(
                        &mut actor.exec.cold_suspended,
                        self_pid,
                        target_pid,
                        dir,
                        now_ns,
                        "rust_send",
                    ) {
                        let old = core::mem::replace(
                            ev,
                            KernelTurnEvent::HeldSelfSend { target: target_pid },
                        );
                        if let KernelTurnEvent::Send { target, payload } = old {
                            *ev = KernelTurnEvent::CausalSend {
                                target,
                                payload,
                                seq_token: None,
                                causal_token: hop,
                            };
                        }
                    }
                }
                KernelTurnEvent::AliasSend { alias_ref, .. } => {
                    let aref = *alias_ref;
                    // The hop names the live owner `alias_owner_pid` resolves, generation
                    // included. A dead alias has no destination to record a hop for.
                    let Some(dst_pid) = dir.alias_owner_pid(aref) else {
                        continue;
                    };
                    if let Some(hop) = crate::provenance::prepare_causal_hop(
                        &mut actor.exec.cold_suspended,
                        self_pid,
                        dst_pid,
                        dir,
                        now_ns,
                        "rust_alias_reply",
                    ) {
                        let old = core::mem::replace(
                            ev,
                            KernelTurnEvent::HeldSelfSend { target: dst_pid },
                        );
                        if let KernelTurnEvent::AliasSend {
                            alias_ref,
                            payload,
                            priority,
                        } = old
                        {
                            *ev = KernelTurnEvent::CausalAliasSend {
                                alias_ref,
                                payload,
                                priority,
                                seq_token: None,
                                causal_token: hop,
                            };
                        }
                    }
                }
                _ => {}
            }
        }
    }
    outcome
}

fn cleanup_active_native_home_before_exit(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
) {
    let act_id = actor.active_activation_id();
    match &mut actor.exec.home {
        ExecutionHome::RustFuture(fh) => fh.cancel_sleep_timer(timer_wheel),
        ExecutionHome::RustFiber(fib) => fib.cancel_sleep_timer(timer_wheel),
        ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
        _ => {}
    }
    if let Some(id) = act_id {
        for (target, monitor_ref) in
            cancel_call_waits_for_activation_in_turn(actor, id, dir, timer_wheel)
        {
            events.push(KernelTurnEvent::Demonitor {
                target,
                monitor_ref,
            });
        }
    }
}

/// `send` trace events for the messages a home sent in its turn: each ahead
/// of its `Send` or `AliasSend` event from `first_event` on, as a BEAM send
/// queues them, then those of the messages a fiber delivered itself.
fn trace_home_sends(
    actor: &Actor,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    events: &mut Vec<KernelTurnEvent>,
    first_event: usize,
    direct_sends: Vec<(SentTo, DetachedTerm)>,
    named_sends: &[(usize, u32)],
) {
    let mut heap = RegionOwner::with_capacity(64, 16);
    let mut trace = |to: SentTo, payload: &DetachedTerm, events: &mut Vec<KernelTurnEvent>| {
        let to = match to.traced_as() {
            Some(word) => word,
            None => match to {
                SentTo::Alias(alias_ref) => alloc_local_ref_on_owner(&mut heap, alias_ref),
                _ => return,
            },
        };
        let msg = payload.materialize_into(&mut heap);
        let traces = crate::trace_ops::build_send_trace(
            &mut heap,
            actor.exec.cold_suspended.as_deref(),
            atoms,
            dir,
            events,
            actor.hot.pid,
            to,
            msg,
        );
        events.extend(
            traces
                .into_iter()
                .map(
                    |(tracer, payload, has_scheduler_id)| KernelTurnEvent::TraceDeliver {
                        tracer,
                        payload,
                        has_scheduler_id: Some(has_scheduler_id),
                    },
                ),
        );
    };
    let turn: Vec<KernelTurnEvent> = events.drain(first_event..).collect();
    for (offset, event) in turn.into_iter().enumerate() {
        match &event {
            KernelTurnEvent::Send { target, payload } => {
                let to = named_sends
                    .iter()
                    .find(|&&(at, _)| at == first_event + offset)
                    .map_or(SentTo::Process(*target), |&(_, name)| SentTo::Name {
                        name,
                        pid: *target,
                    });
                trace(to, payload, events);
            }
            KernelTurnEvent::AliasSend {
                alias_ref, payload, ..
            } => trace(SentTo::Alias(*alias_ref), payload, events),
            _ => {}
        }
        events.push(event);
    }
    for (to, payload) in &direct_sends {
        trace(*to, payload, events);
    }
}

fn push_home_send(
    events: &mut Vec<KernelTurnEvent>,
    named_sends: &mut Vec<(usize, u32)>,
    to: SentTo,
    payload: DetachedTerm,
) {
    let Some(target) = to.process() else {
        return;
    };
    if let SentTo::Name { name, .. } = to {
        named_sends.push((events.len(), name));
    }
    events.push(KernelTurnEvent::Send { target, payload });
}

fn push_service_sends(
    events: &mut Vec<KernelTurnEvent>,
    named_sends: &mut Vec<(usize, u32)>,
    outbound: Vec<(RawWord, DetachedTerm)>,
    names: &[(usize, u32)],
) {
    for (index, (target, payload)) in outbound.into_iter().enumerate() {
        if let Some(&(_, name)) = names.iter().find(|&&(at, _)| at == index) {
            named_sends.push((events.len(), name));
        }
        events.push(KernelTurnEvent::Send { target, payload });
    }
}

#[allow(clippy::too_many_arguments)]
fn record_popped_mailbox_traces(
    sched_id: u16,
    pid: RawWord,
    home_tag_u8: u8,
    reds: u32,
    gates: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    heap: &RegionOwner,
    popped_traces: &[(RawWord, dreamvm_core_actor::MessageCausalToken)],
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    mirror_flight: bool,
) {
    for (msg, ctok) in popped_traces {
        crate::provenance::apply_received_causal_token(gates, cold, ctok.clone());
        let msg_fp32 = crate::provenance::fingerprint_word_32(heap, *msg);
        local_ring.record_local(
            local_seq,
            sched_id,
            pid,
            home_tag_u8,
            DescheduleReason::None,
            FlightKind::Recv,
            reds,
            u64::from(msg_fp32),
            now_ns,
        );
        if mirror_flight {
            flight_ring.record(
                sched_id,
                pid,
                home_tag_u8,
                FlightKind::Recv,
                reds,
                u64::from(msg_fp32),
            );
        }
    }
}

/// A same-pid apply a Rust home asked for in this turn.
struct SamePidApply {
    mod_name: String,
    fun_name: String,
    args: Vec<RawWord>,
    catch_exceptions: bool,
}

enum NativeDone {
    Raw(RawWord),
    Outcome(AsyncFunOutcome),
}

#[allow(clippy::too_many_arguments)]
fn emit_call_wait_events(
    actor: &mut Actor,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
    atom_gen_call: u32,
    atom_alias: u32,
    activation_id: u64,
    alias_ref: u64,
    mon_ref: u64,
    target: RawWord,
    req_payload: DetachedTerm,
    deadline: CallDeadline,
    sink: CallWaitSink,
) {
    let Ok(call_det) = prepare_call_wait_submission(
        actor,
        timer_wheel,
        atom_gen_call,
        atom_alias,
        activation_id,
        alias_ref,
        mon_ref,
        target,
        req_payload,
        deadline,
        sink,
    ) else {
        return;
    };
    events.push(KernelTurnEvent::Monitor {
        target,
        monitor_ref: mon_ref,
        named_target_atom: 0,
    });
    events.push(KernelTurnEvent::Send {
        target,
        payload: call_det,
    });
}

#[allow(clippy::too_many_arguments)]
fn drive_home_turn(
    sched_id: u16,
    actor: &mut Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    self_term_out: &mut Option<DetachedTerm>,
    traced_sends: Option<&mut Vec<(SentTo, DetachedTerm)>>,
    named_sends: &mut Vec<(usize, u32)>,
    scratch: &mut PolyglotTurnScratch<'_>,
) -> TurnOutcome {
    let pid = actor.hot.pid;
    let atom_gen_call = atoms.intern("$gen_call");
    let atom_gen_cast = atoms.intern("$gen_cast");
    let atom_alias = atoms.intern("alias");
    let mirror_flight = (actor.hot.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
        && !std::ptr::eq(local_ring, flight_ring);

    // Clear any stale pre-turn `active_wake_pending` before polling the top activation;
    // any wakeup recorded *during* polling sets it fresh and forces `TurnOutcome::YIELD`.
    if let Some(cold) = actor.exec.cold_suspended.as_mut() {
        cold.active_wake_pending = false;
    }

    struct PendingStartCall {
        act_id: u64,
        alias_ref: u64,
        mon_ref: u64,
        target: RawWord,
        req_payload: DetachedTerm,
        deadline: CallDeadline,
        sink: CallWaitSink,
    }

    let mut apply_req: Option<SamePidApply> = None;
    let mut native_done: Option<NativeDone> = None;
    let mut pending_start_calls: Vec<PendingStartCall> = Vec::new();

    let mut outcome = match &mut actor.exec.home {
        ExecutionHome::RustFuture(fh) => {
            let act_id = fh.activation_id;
            let mut popped_traces = Vec::new();
            let is_ext = fh.is_external();
            let poll_res = if is_ext {
                fh.satisfy_external_recv_demands(
                    &mut actor.exec.mailbox,
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    &mut actor.exec.heap,
                    &mut popped_traces,
                );
                fh.poll_future()
            } else {
                fh.poll_future_with_mailbox(
                    &mut actor.exec.mailbox,
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    &mut actor.exec.heap,
                    &mut popped_traces,
                )
            };
            record_popped_mailbox_traces(
                sched_id,
                pid,
                actor.hot.home_tag as u8,
                actor.hot.reds,
                &mut actor.hot.gates,
                &mut actor.exec.cold_suspended,
                &actor.exec.heap,
                &popped_traces,
                flight_ring,
                local_ring,
                local_seq,
                now_ns,
                mirror_flight,
            );

            let cmds = fh.drain_commands();
            let mut pdict_answered = false;
            for cmd in cmds {
                match cmd {
                    AsyncDriverCommand::Send { to, payload } => {
                        push_home_send(events, named_sends, to, payload);
                    }
                    AsyncDriverCommand::AliasSend { alias_ref, payload } => {
                        events.push(KernelTurnEvent::AliasSend {
                            alias_ref,
                            payload,
                            priority: false,
                        });
                    }
                    AsyncDriverCommand::Effect(effect) => {
                        push_process_effect(
                            &mut actor.exec.links,
                            &mut actor.exec.cold_suspended,
                            effect,
                            atoms,
                            events,
                        );
                    }
                    AsyncDriverCommand::StartCall {
                        target,
                        req_payload,
                        deadline,
                        cell,
                    } => {
                        let alias_ref = cell.alias_ref;
                        let mon_ref = cell.mon_ref;
                        pending_start_calls.push(PendingStartCall {
                            act_id,
                            alias_ref,
                            mon_ref,
                            target,
                            req_payload,
                            deadline,
                            sink: CallWaitSink::Async(cell),
                        });
                    }
                    AsyncDriverCommand::ApplyBeam {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                    } => {
                        debug_assert!(
                            apply_req.is_none(),
                            "AsyncFutureHome::drain_commands must emit at most one ApplyBeam per turn"
                        );
                        let raw_args = args
                            .iter()
                            .map(|a| a.materialize_into(&mut actor.exec.heap))
                            .collect();
                        apply_req = Some(SamePidApply {
                            mod_name,
                            fun_name,
                            args: raw_args,
                            catch_exceptions,
                        });
                    }
                    AsyncDriverCommand::Pdict { key, value, seq } => {
                        let previous = dreamvm_core_actor::exchange_pdict_entry(
                            &mut actor.exec.cold_suspended,
                            &mut actor.exec.heap,
                            key,
                            value,
                        );
                        fh.deliver_pdict_value(seq, previous);
                        pdict_answered = true;
                    }
                    AsyncDriverCommand::PdictExact { key, value, seq } => {
                        let previous = dreamvm_core_actor::exchange_pdict_entry_exact(
                            &mut actor.exec.heap,
                            Some(atoms),
                            &key,
                            value.as_ref(),
                        );
                        fh.deliver_pdict_value(seq, previous);
                        pdict_answered = true;
                    }
                }
            }

            let slept = fh.settle_sleeps(timer_wheel, pid);
            fh.wake_external();
            match poll_res {
                Poll::Ready(ret_val) => {
                    fh.cancel_sleep_timer(timer_wheel);
                    let slot_outcome = fh
                        .outcome_slot
                        .as_ref()
                        .and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).take());
                    native_done = Some(match slot_outcome {
                        Some(out) => NativeDone::Outcome(out),
                        None => NativeDone::Raw(ret_val),
                    });
                    TurnOutcome::completed(ret_val)
                }
                Poll::Pending => {
                    let repoll = (pdict_answered || slept) && !is_ext;
                    if apply_req.is_some() || fh.has_pending_apply() || repoll {
                        TurnOutcome::YIELD
                    } else if fh.active_recv_demand().is_some() {
                        TurnOutcome::WAITING_RECV
                    } else {
                        TurnOutcome::WAITING_NATIVE
                    }
                }
            }
        }
        ExecutionHome::RustService(svc) => {
            let mut outbound = Vec::new();
            let mut alias_outbound = Vec::new();
            let lineage_armed = (actor.hot.gates & gate_bits::STATE_LINEAGE) != 0;
            let pre_digest = lineage_armed
                .then(|| svc.inspect_crash_summary(false))
                .flatten()
                .map(|s| crate::provenance::digest_str_fnv1a(&s));
            let pending = actor
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|cold| cold.pending_service_step.take())
                .or_else(|| {
                    svc.step_pending(
                        pid,
                        &mut actor.exec.heap,
                        &mut outbound,
                        &mut alias_outbound,
                    )
                });
            let step = if let Some(step) = pending {
                step
            } else {
                let heap_ref = &actor.exec.heap;
                let Some((msg, ctok)) = actor.exec.mailbox.pop_matching_with_causal(
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    |w| svc.accepts_message(heap_ref, w),
                ) else {
                    return TurnOutcome::WAITING_RECV;
                };
                crate::provenance::apply_received_causal_token(
                    &mut actor.hot.gates,
                    &mut actor.exec.cold_suspended,
                    ctok,
                );
                if lineage_armed {
                    let msg_hash = crate::provenance::digest_word_bounded(&actor.exec.heap, msg, 4);
                    let sender_pid = actor
                        .exec
                        .cold_suspended
                        .as_deref()
                        .and_then(|c| c.causal_token.as_deref())
                        .map_or(RawWord::NIL, |t| t.parent_pid);
                    let cold = actor
                        .exec
                        .cold_suspended
                        .get_or_insert_with(ColdSuspendedState::new_empty);
                    let ring = cold.state_lineage.get_or_insert_with(|| {
                        Box::new(dreamvm_core_actor::StateLineageRing::new())
                    });
                    ring.note_inbound_message(sender_pid, msg_hash);
                }
                let msg_fp32 = crate::provenance::fingerprint_word_32(&actor.exec.heap, msg);
                local_ring.record_local(
                    local_seq,
                    sched_id,
                    pid,
                    actor.hot.home_tag as u8,
                    DescheduleReason::None,
                    FlightKind::Recv,
                    actor.hot.reds,
                    u64::from(msg_fp32),
                    now_ns,
                );
                if mirror_flight {
                    flight_ring.record(
                        sched_id,
                        pid,
                        actor.hot.home_tag as u8,
                        FlightKind::Recv,
                        actor.hot.reds,
                        u64::from(msg_fp32),
                    );
                }
                let is_sens = actor
                    .exec
                    .cold_suspended
                    .as_deref()
                    .is_some_and(|c| c.sensitive);
                svc.set_sensitive_hint(is_sens);
                svc.step_message(
                    pid,
                    msg,
                    atom_gen_call,
                    atom_gen_cast,
                    &mut actor.exec.heap,
                    &mut outbound,
                    &mut alias_outbound,
                )
            };
            if lineage_armed && let Some(post_s) = svc.inspect_crash_summary(false) {
                let post_digest = crate::provenance::digest_str_fnv1a(&post_s);
                let cold = actor
                    .exec
                    .cold_suspended
                    .get_or_insert_with(ColdSuspendedState::new_empty);
                let ring = cold
                    .state_lineage
                    .get_or_insert_with(|| Box::new(dreamvm_core_actor::StateLineageRing::new()));
                let _ = ring.record_if_changed(pre_digest, post_digest, now_ns);
            }
            dreamvm_core_actor::flush_monitors(
                &mut actor.exec.cold_suspended,
                svc.take_flushed_monitors(),
            );
            push_service_sends(events, named_sends, outbound, &svc.take_send_names());
            for (alias_ref, payload) in alias_outbound {
                events.push(KernelTurnEvent::AliasSend {
                    alias_ref,
                    payload,
                    priority: false,
                });
            }
            match step {
                ServiceTurnStep::WaitForMessage => TurnOutcome::WAITING_RECV,
                ServiceTurnStep::YieldMore => {
                    let heap_ref = &actor.exec.heap;
                    if svc.has_pending_work()
                        || actor
                            .exec
                            .mailbox
                            .has_matching(actor.hot.msg_head, |w| svc.accepts_message(heap_ref, w))
                    {
                        TurnOutcome::YIELD
                    } else {
                        TurnOutcome::WAITING_RECV
                    }
                }
                ServiceTurnStep::ApplyBeam {
                    mod_name,
                    fun_name,
                    args,
                    catch_exceptions,
                } => {
                    apply_req = Some(SamePidApply {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                    });
                    TurnOutcome::YIELD
                }
                ServiceTurnStep::Stop { reason } => {
                    if matches!(reason, DetachedTerm::Immediate(w)
                        if w == RawWord::atom(dreamvm_core_word::ATOM_NORMAL))
                    {
                        TurnOutcome::completed(RawWord::atom(ATOM_OK))
                    } else if let Some(exit) =
                        proc_lib_exit(&mut actor.exec.heap, code_server, atoms, &reason)
                    {
                        apply_req = Some(exit);
                        TurnOutcome::YIELD
                    } else {
                        *self_term_out = Some(reason);
                        TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)
                    }
                }
                ServiceTurnStep::StopReported { reason, report } => {
                    if matches!(reason, DetachedTerm::Immediate(w)
                        if w == RawWord::atom(dreamvm_core_word::ATOM_NORMAL))
                    {
                        TurnOutcome::completed(RawWord::atom(ATOM_OK))
                    } else if let Some(exit) =
                        gen_server_exit(&mut actor.exec.heap, code_server, atoms, &reason, &report)
                    {
                        apply_req = Some(exit);
                        TurnOutcome::YIELD
                    } else {
                        *self_term_out = Some(reason);
                        TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)
                    }
                }
            }
        }
        ExecutionHome::RustFiber(fib) => {
            if fib.waiting_sleep && !fib.sleep_fired {
                TurnOutcome::WAITING_NATIVE
            } else {
                if fib.waiting_sleep && fib.sleep_fired {
                    fib.waiting_sleep = false;
                    fib.sleep_fired = false;
                }
                let act_id = fib.activation_id;
                let apply_outcome = fib.pending_resume.take();
                let call_outcome = fib.call_outcome.take();
                let accepted_down_refs = core::mem::take(&mut fib.accepted_down_refs);
                let mut outbound = Vec::new();
                let mut popped_traces = Vec::new();
                let step = {
                    let mut fctx = FiberCtx {
                        self_pid: pid,
                        activation_id: act_id,
                        heap: &mut actor.exec.heap,
                        cold: &mut actor.exec.cold_suspended,
                        mailbox: &mut actor.exec.mailbox,
                        msg_head: &mut actor.hot.msg_head,
                        save_cursor: &mut actor.hot.save_cursor,
                        popped_traces: &mut popped_traces,
                        apply_outcome,
                        call_outcome,
                        accepted_down_refs,
                        outbound: &mut outbound,
                        traced_sends,
                    };
                    fib.coro.resume(&mut fctx)
                };
                record_popped_mailbox_traces(
                    sched_id,
                    pid,
                    actor.hot.home_tag as u8,
                    actor.hot.reds,
                    &mut actor.hot.gates,
                    &mut actor.exec.cold_suspended,
                    &actor.exec.heap,
                    &popped_traces,
                    flight_ring,
                    local_ring,
                    local_seq,
                    now_ns,
                    mirror_flight,
                );
                for (target, payload) in outbound {
                    events.push(KernelTurnEvent::Send { target, payload });
                }
                match step {
                    FiberStep::Yield => TurnOutcome::YIELD,
                    FiberStep::WaitRecv => {
                        if actor.exec.mailbox.has_unread(actor.hot.msg_head) {
                            TurnOutcome::YIELD
                        } else {
                            TurnOutcome::WAITING_RECV
                        }
                    }
                    FiberStep::WaitNative => {
                        if fib.call_outcome.is_some() {
                            TurnOutcome::YIELD
                        } else {
                            TurnOutcome::WAITING_NATIVE
                        }
                    }
                    FiberStep::WaitSleep { delay_ms } => {
                        fib.cancel_sleep_timer(timer_wheel);
                        if delay_ms == 0 {
                            TurnOutcome::YIELD
                        } else {
                            let seq = dreamvm_core_actor::alloc_native_sleep_seq();
                            let tok = timer_wheel.schedule_tagged(
                                delay_ms,
                                pid.0,
                                dreamvm_core_actor::TIMER_KIND_NATIVE_SLEEP,
                                seq,
                            );
                            fib.sleep_timer = tok;
                            fib.sleep_seq = seq;
                            fib.waiting_sleep = true;
                            fib.sleep_fired = false;
                            TurnOutcome::WAITING_NATIVE
                        }
                    }
                    FiberStep::StartCall {
                        target,
                        req_payload,
                        deadline,
                    } => {
                        let alias_ref = dir.pack_local_alias_ref(pid, true, false);
                        let mon_ref = dreamvm_core_actor::alloc_kernel_ref_id();
                        pending_start_calls.push(PendingStartCall {
                            act_id,
                            alias_ref,
                            mon_ref,
                            target,
                            req_payload,
                            deadline,
                            sink: CallWaitSink::Fiber {
                                activation_id: act_id,
                            },
                        });
                        TurnOutcome::WAITING_NATIVE
                    }
                    FiberStep::ApplyBeam {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                    } => {
                        apply_req = Some(SamePidApply {
                            mod_name,
                            fun_name,
                            args,
                            catch_exceptions,
                        });
                        TurnOutcome::YIELD
                    }
                    FiberStep::Done(val) => {
                        fib.cancel_sleep_timer(timer_wheel);
                        let slot_outcome = fib
                            .outcome_slot
                            .as_ref()
                            .and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).take());
                        native_done = Some(match slot_outcome {
                            Some(out) => NativeDone::Outcome(out),
                            None => NativeDone::Raw(val),
                        });
                        TurnOutcome::completed(val)
                    }
                }
            }
        }
        ExecutionHome::RustThread(th) => {
            let act_id = th.bridge.activation_id;
            let mut popped_traces = Vec::new();
            let still_demanding = th.bridge.satisfy_mailbox_demands(
                &mut actor.exec.mailbox,
                &mut actor.hot.msg_head,
                &mut actor.hot.save_cursor,
                &mut actor.exec.heap,
                &mut popped_traces,
            );
            record_popped_mailbox_traces(
                sched_id,
                pid,
                actor.hot.home_tag as u8,
                actor.hot.reds,
                &mut actor.hot.gates,
                &mut actor.exec.cold_suspended,
                &actor.exec.heap,
                &popped_traces,
                flight_ring,
                local_ring,
                local_seq,
                now_ns,
                mirror_flight,
            );
            let effects = th.bridge.drain_from_thread();
            let mut thread_outcome: Option<TurnOutcome> = None;
            for eff in effects {
                match eff {
                    ThreadOutboundEffect::Send { to, payload } => {
                        push_home_send(events, named_sends, to, payload);
                    }
                    ThreadOutboundEffect::AliasSend { alias_ref, payload } => {
                        events.push(KernelTurnEvent::AliasSend {
                            alias_ref,
                            payload,
                            priority: false,
                        });
                    }
                    ThreadOutboundEffect::Effect(effect) => {
                        let demonitor_ref = match effect {
                            ProcessEffect::Demonitor { monitor_ref, .. } => Some(monitor_ref),
                            _ => None,
                        };
                        let had_outbound = demonitor_ref.is_some_and(|mon_ref| {
                            actor.exec.cold_suspended.as_ref().is_some_and(|cold| {
                                cold.outbound_monitors
                                    .iter()
                                    .any(|m| m.monitor_ref == mon_ref)
                            })
                        });
                        push_process_effect(
                            &mut actor.exec.links,
                            &mut actor.exec.cold_suspended,
                            effect,
                            atoms,
                            events,
                        );
                        if let Some(mon_ref) = demonitor_ref {
                            th.bridge.finish_demonitor(mon_ref, had_outbound);
                        }
                    }
                    ThreadOutboundEffect::Pdict { key, value } => {
                        let prev = dreamvm_core_actor::exchange_pdict_entry(
                            &mut actor.exec.cold_suspended,
                            &mut actor.exec.heap,
                            key,
                            value,
                        );
                        th.bridge.push_pdict_reply(prev);
                    }
                    ThreadOutboundEffect::PdictExact { key, value } => {
                        let prev = dreamvm_core_actor::exchange_pdict_entry_exact(
                            &mut actor.exec.heap,
                            Some(atoms),
                            &key,
                            value.as_ref(),
                        );
                        th.bridge.push_pdict_reply(prev);
                    }
                    ThreadOutboundEffect::StartCall {
                        target,
                        req_payload,
                        deadline,
                    } => {
                        let alias_ref = dir.pack_local_alias_ref(pid, true, false);
                        let mon_ref = dreamvm_core_actor::alloc_kernel_ref_id();
                        pending_start_calls.push(PendingStartCall {
                            act_id,
                            alias_ref,
                            mon_ref,
                            target,
                            req_payload,
                            deadline,
                            sink: CallWaitSink::Thread(Arc::clone(&th.bridge)),
                        });
                    }
                    ThreadOutboundEffect::ApplyBeam {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                    } => {
                        let raw_args = args
                            .iter()
                            .map(|a| a.materialize_into(&mut actor.exec.heap))
                            .collect();
                        apply_req = Some(SamePidApply {
                            mod_name,
                            fun_name,
                            args: raw_args,
                            catch_exceptions,
                        });
                    }
                    ThreadOutboundEffect::FinishedOk(ret_det) => {
                        let slot_outcome = th
                            .outcome_slot
                            .as_ref()
                            .and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).take());
                        match slot_outcome {
                            Some(out) => {
                                native_done = Some(NativeDone::Outcome(out));
                                thread_outcome =
                                    Some(TurnOutcome::completed(RawWord::atom(ATOM_OK)));
                            }
                            None => {
                                let ret_w = ret_det.materialize_into(&mut actor.exec.heap);
                                native_done = Some(NativeDone::Raw(ret_w));
                                thread_outcome = Some(TurnOutcome::completed(ret_w));
                            }
                        }
                        break;
                    }
                    ThreadOutboundEffect::FinishedOutcome(out) => {
                        native_done = Some(NativeDone::Outcome(out));
                        thread_outcome = Some(TurnOutcome::completed(RawWord::atom(ATOM_OK)));
                        break;
                    }
                    ThreadOutboundEffect::FinishedExit(reason_det) => {
                        let has_beam_caller = actor
                            .exec
                            .cold_suspended
                            .as_deref()
                            .and_then(|c| c.caller_frames.last())
                            .is_some_and(|f| matches!(f, ParkedActivation::Beam(_)));
                        if has_beam_caller {
                            native_done = Some(NativeDone::Outcome(AsyncFunOutcome::Raised {
                                class_atom: ATOM_ERROR,
                                reason: reason_det,
                                stacktrace: None,
                                error_info_module: None,
                            }));
                            thread_outcome = Some(TurnOutcome::completed(RawWord::atom(ATOM_OK)));
                        } else {
                            *self_term_out = Some(reason_det);
                            thread_outcome = Some(TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION));
                        }
                        break;
                    }
                }
            }
            if let Some(done_out) = thread_outcome {
                done_out
            } else if apply_req.is_some() {
                TurnOutcome::YIELD
            } else if still_demanding {
                TurnOutcome::WAITING_RECV
            } else {
                TurnOutcome::WAITING_NATIVE
            }
        }
        ExecutionHome::Beam(_) | ExecutionHome::RustAsync(_) => unreachable!(),
    };

    for call in pending_start_calls {
        emit_call_wait_events(
            actor,
            timer_wheel,
            events,
            atom_gen_call,
            atom_alias,
            call.act_id,
            call.alias_ref,
            call.mon_ref,
            call.target,
            call.req_payload,
            call.deadline,
            call.sink,
        );
    }

    drain_retired_pending_requests(actor, dir, timer_wheel, events);

    // If an in-turn wakeup arrived for the active native activation while it was polling,
    // convert `WaitingNative` / `WaitingRecv` into `Yield` so it re-polls immediately.
    if native_done.is_none()
        && apply_req.is_none()
        && actor
            .exec
            .cold_suspended
            .as_mut()
            .is_some_and(|c| core::mem::take(&mut c.active_wake_pending))
        && matches!(
            outcome.kind,
            dreamvm_core_actor::TurnKind::WaitingNative | dreamvm_core_actor::TurnKind::WaitingRecv
        )
    {
        outcome = TurnOutcome::YIELD;
    }

    if let Some(done) = native_done {
        if let Some(act_id) = actor.active_activation_id() {
            for (target, monitor_ref) in
                cancel_call_waits_for_activation_in_turn(actor, act_id, dir, timer_wheel)
            {
                events.push(KernelTurnEvent::Demonitor {
                    target,
                    monitor_ref,
                });
            }
        }
        let has_beam_caller = actor
            .exec
            .cold_suspended
            .as_deref()
            .and_then(|c| c.caller_frames.last())
            .is_some_and(|f| matches!(f, ParkedActivation::Beam(_)));
        if has_beam_caller {
            let fun_out = match done {
                NativeDone::Outcome(out) => out,
                NativeDone::Raw(w) => {
                    let parked_slot_out = actor
                        .exec
                        .cold_suspended
                        .as_mut()
                        .and_then(|c| c.caller_frames.last_mut())
                        .and_then(|f| match f {
                            ParkedActivation::Beam(b) => b
                                .outcome_slot
                                .as_ref()
                                .and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).take()),
                            ParkedActivation::Native(_) => None,
                        });
                    parked_slot_out.unwrap_or_else(|| {
                        AsyncFunOutcome::Returned(DetachedTerm::from_owner(&mut actor.exec.heap, w))
                    })
                }
            };
            return resume_beam_caller_from_native(
                sched_id,
                actor,
                code_server,
                atoms,
                dir,
                timer_wheel,
                events,
                flight_ring,
                local_ring,
                local_seq,
                now_ns,
                self_term_out,
                scratch,
                fun_out,
            );
        }
        return outcome;
    }

    if apply_req.is_none()
        && matches!(
            outcome.kind,
            dreamvm_core_actor::TurnKind::Yield
                | dreamvm_core_actor::TurnKind::WaitingRecv
                | dreamvm_core_actor::TurnKind::WaitingNative
        )
    {
        collect_native_home_young(actor);
    }

    if let Some(SamePidApply {
        mod_name,
        fun_name,
        args,
        catch_exceptions,
    }) = apply_req
    {
        return enter_same_pid_beam_apply(
            sched_id,
            actor,
            code_server,
            atoms,
            dir,
            &mod_name,
            &fun_name,
            &args,
            catch_exceptions,
            events,
            flight_ring,
            local_ring,
            local_seq,
            now_ns,
            self_term_out,
        );
    }

    actor.reclaim_cold_if_quiescent();
    outcome
}

fn collect_native_home_young(actor: &mut Actor) {
    if !matches!(
        actor.exec.home,
        ExecutionHome::RustService(_) | ExecutionHome::RustFiber(_) | ExecutionHome::RustThread(_)
    ) {
        return;
    }
    let min_heap_words = match actor.exec.cold_suspended.as_deref() {
        Some(cold) if cold.pending_service_step.is_some() => return,
        Some(cold) => cold.min_heap_size as usize,
        None => DEFAULT_MIN_HEAP_WORDS,
    };
    let heap = &actor.exec.heap;
    if heap.young_used() > (2 * heap.young_mature_limit).max(min_heap_words) {
        let _ = actor.collect_minor_all(None);
    }
}

const DEFAULT_MIN_HEAP_WORDS: usize = 233;

fn push_process_effect(
    links: &mut Vec<RawWord, OriginAlloc<Processes>>,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    effect: ProcessEffect,
    atoms: &AtomTable,
    events: &mut Vec<KernelTurnEvent>,
) {
    effect.record(links, cold);
    if let ProcessEffect::Monitor { target, .. } | ProcessEffect::Demonitor { target, .. } = effect
        && target == RawWord::NIL
    {
        return;
    }
    events.push(match effect {
        ProcessEffect::Link { target } => KernelTurnEvent::Link { target },
        ProcessEffect::Unlink { target } => KernelTurnEvent::Unlink { target },
        ProcessEffect::Monitor {
            target,
            monitor_ref,
        } => KernelTurnEvent::Monitor {
            target,
            monitor_ref,
            named_target_atom: 0,
        },
        ProcessEffect::Demonitor {
            target,
            monitor_ref,
        } => KernelTurnEvent::Demonitor {
            target,
            monitor_ref,
        },
        ProcessEffect::Exit { target, reason } => {
            let direct_kill = reason.as_atom() == Some(atoms.intern("kill"));
            KernelTurnEvent::Exit {
                target,
                reason,
                direct_kill,
            }
        }
    });
}

fn proc_lib_exit(
    heap: &mut RegionOwner,
    code_server: &CodeServer,
    atoms: &AtomTable,
    reason: &DetachedTerm,
) -> Option<SamePidApply> {
    let initial_call = RawWord::atom(atoms.intern("$initial_call"));
    if !heap
        .process_dict_slice()
        .iter()
        .any(|&(key, _)| key == initial_call)
    {
        return None;
    }
    code_server.get_active(atoms.intern("proc_lib"))?;
    let reason = reason.materialize_into(heap);
    let idx = heap.alloc_young(2);
    heap.young[idx] = reason;
    heap.young[idx + 1] = RawWord::nil();
    let exit_args = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
    Some(SamePidApply {
        mod_name: "proc_lib".to_owned(),
        fun_name: "wake_up".to_owned(),
        args: vec![
            RawWord::atom(atoms.intern("__dreamvm_host")),
            RawWord::atom(atoms.intern("raise_exit")),
            exit_args,
        ],
        catch_exceptions: false,
    })
}

fn gen_server_exit(
    heap: &mut RegionOwner,
    code_server: &CodeServer,
    atoms: &AtomTable,
    reason: &DetachedTerm,
    report: &TerminateReport,
) -> Option<SamePidApply> {
    code_server.get_active(atoms.intern("logger"))?;
    let args: Vec<RawWord> = [
        &report.name,
        &report.last_message,
        &report.state,
        &report.client,
        reason,
    ]
    .into_iter()
    .map(|term| term.materialize_into(heap))
    .collect();
    let (host, stop) = (atoms.intern("__dreamvm_host"), atoms.intern("stop_service"));
    let initial_call = RawWord::atom(atoms.intern("$initial_call"));
    let proc_lib_child = heap
        .process_dict_slice()
        .iter()
        .any(|&(k, _)| k == initial_call)
        && code_server.get_active(atoms.intern("proc_lib")).is_some();
    if !proc_lib_child {
        return Some(SamePidApply {
            mod_name: "__dreamvm_host".to_owned(),
            fun_name: "stop_service".to_owned(),
            args,
            catch_exceptions: false,
        });
    }
    let mut arg_list = RawWord::nil();
    for &arg in args.iter().rev() {
        let idx = heap.alloc_young(2);
        heap.young[idx] = arg;
        heap.young[idx + 1] = arg_list;
        arg_list = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
    }
    Some(SamePidApply {
        mod_name: "proc_lib".to_owned(),
        fun_name: "wake_up".to_owned(),
        args: vec![RawWord::atom(host), RawWord::atom(stop), arg_list],
        catch_exceptions: false,
    })
}

#[allow(clippy::too_many_arguments)]
fn enter_same_pid_beam_apply(
    sched_id: u16,
    actor: &mut Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    mod_name: &str,
    fun_name: &str,
    args: &[RawWord],
    catch_exceptions: bool,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    self_term_out: &mut Option<DetachedTerm>,
) -> TurnOutcome {
    let mod_atom = atoms.intern(mod_name);
    let fun_atom = atoms.intern(fun_name);
    let cur_depth = actor
        .exec
        .cold_suspended
        .as_deref()
        .map_or(0, |c| c.caller_frames.len());
    if cur_depth >= dreamvm_core_actor::MAX_ACTIVATION_DEPTH {
        let reason = RawWord::atom(atoms.intern("system_limit"));
        if catch_exceptions {
            deliver_boundary_to_current_home(
                actor,
                BoundaryOutcome::Caught {
                    class: RawWord::atom(ATOM_ERROR),
                    reason,
                    stacktrace: RawWord::nil(),
                },
                events,
            );
            return TurnOutcome::YIELD;
        }
        *self_term_out = Some(DetachedTerm::immediate(reason));
        return TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION);
    }
    let Ok(arity) = u8::try_from(args.len()) else {
        let reason = RawWord::atom(atoms.intern(if args.len() < 1023 {
            "undef"
        } else {
            "system_limit"
        }));
        if catch_exceptions {
            deliver_boundary_to_current_home(
                actor,
                BoundaryOutcome::Caught {
                    class: RawWord::atom(ATOM_ERROR),
                    reason,
                    stacktrace: RawWord::nil(),
                },
                events,
            );
            return TurnOutcome::YIELD;
        }
        *self_term_out = Some(DetachedTerm::immediate(reason));
        return TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION);
    };

    let mod_arc = Arc::new(CodeModule::new_ext_call_trampoline(
        mod_atom, fun_atom, arity,
    ));
    let (mod_id, entry_pc) = (u32::MAX, 0);

    let aux = ((mod_atom as u64) << 32) | (fun_atom as u64);
    local_ring.record_local(
        local_seq,
        sched_id,
        actor.hot.pid,
        actor.hot.home_tag as u8,
        DescheduleReason::None,
        FlightKind::BoundaryCross,
        actor.hot.reds,
        aux,
        now_ns,
    );
    if (actor.hot.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
        && !std::ptr::eq(local_ring, flight_ring)
    {
        flight_ring.record(
            sched_id,
            actor.hot.pid,
            actor.hot.home_tag as u8,
            FlightKind::BoundaryCross,
            actor.hot.reds,
            aux,
        );
    }

    let mut ic_table: Vec<u32, OriginAlloc<Processes>> =
        Vec::with_capacity_in(mod_arc.ic_count, OriginAlloc::new());
    ic_table.resize(mod_arc.ic_count, 0u32);
    let beam_home = BeamHome {
        module: mod_arc,
        active_mod_id: mod_id,
        initial_slack_compacted: false,
        ic_table,
        call_frames: Vec::new_in(OriginAlloc::new()),
        catch_frames: Vec::new_in(OriginAlloc::new()),
        saved_words: Vec::new_in(OriginAlloc::new()),
        young_stack_watermark: 0,
    };

    actor
        .exec
        .heap
        .adopt_literals(&code_server.global_literals());
    actor.reserve_x_regs(args.len());
    for (i, &arg) in args.iter().enumerate() {
        actor.set_reg(i, arg);
    }
    actor.hot.pc = entry_pc;

    let activation_id = actor
        .active_activation_id()
        .unwrap_or_else(alloc_activation_id);
    let prev_tag = actor.hot.home_tag;
    actor.hot.home_tag = HomeTag::Beam;
    actor.hot.gates |= gate_bits::SUSPENDED_CONT;
    let prev_home = core::mem::replace(&mut actor.exec.home, ExecutionHome::Beam(beam_home));

    let has_beam_caller = actor.exec.cold_suspended.as_deref().is_some_and(|c| {
        c.caller_frames
            .iter()
            .any(|f| matches!(f, ParkedActivation::Beam(_)))
    });
    let (native_mfa, boundary_kind) = match actor
        .exec
        .cold_suspended
        .as_deref()
        .and_then(|c| c.caller_frames.last())
    {
        Some(ParkedActivation::Beam(b)) => {
            let kind = match b.call_site.site_kind {
                dreamvm_core_actor::NativeCallSiteKind::CapturedFun => BoundaryKind::Callback,
                dreamvm_core_actor::NativeCallSiteKind::ExportBif { .. }
                | dreamvm_core_actor::NativeCallSiteKind::PrivateNifStub => BoundaryKind::Bif,
            };
            (b.call_site.callee_mfa, kind)
        }
        _ => {
            let m = atoms.intern("dreamvm_native");
            let f = dir.native_type_name(actor.hot.pid).unwrap_or_else(|| {
                let kind_str = match prev_tag {
                    HomeTag::RustFiber => "fiber",
                    HomeTag::RustThread => "thread",
                    HomeTag::RustService => "gen_server",
                    _ => "async",
                };
                atoms.intern(kind_str)
            });
            let kind = match prev_tag {
                HomeTag::RustService => BoundaryKind::Service,
                _ if has_beam_caller => BoundaryKind::Callback,
                _ => BoundaryKind::Import,
            };
            ((m, f, 0), kind)
        }
    };
    let suppress_in_beam_trace = !catch_exceptions
        && ((atoms.eq_str(mod_atom, "proc_lib") && atoms.eq_str(fun_atom, "wake_up"))
            || atoms.eq_str(mod_atom, "__dreamvm_host"));
    let wake_pending = actor
        .exec
        .cold_suspended
        .as_mut()
        .is_some_and(|c| core::mem::take(&mut c.active_wake_pending));
    let cold = actor.cold_mut();
    cold.caller_frames
        .push(ParkedActivation::Native(ParkedNativeActivation {
            activation_id,
            home_tag: prev_tag,
            native: prev_home,
            mfa: native_mfa,
            boundary_kind,
            suppress_in_beam_trace,
            wake_pending,
            catch_beam_exceptions: catch_exceptions,
            pending_resume: None,
        }));

    TurnOutcome::YIELD
}

/// Restores the outer `ParkedBeamActivation` when a same-pid native activation completes or
/// raises, advancing `pc` (`NextInsn`), popping `call_frames` (`TailReturn`), or unwinding into
/// the outer `BeamHome`'s active `CatchFrame`s!
#[allow(clippy::too_many_arguments)]
pub(crate) fn resume_beam_caller_from_native(
    sched_id: u16,
    actor: &mut Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    self_term_out: &mut Option<DetachedTerm>,
    scratch: &mut PolyglotTurnScratch<'_>,
    outcome: AsyncFunOutcome,
) -> TurnOutcome {
    let Some(ParkedActivation::Beam(parked_beam)) = actor
        .exec
        .cold_suspended
        .as_mut()
        .and_then(|c| c.caller_frames.pop())
    else {
        return TurnOutcome::completed(RawWord::atom(ATOM_OK));
    };
    if actor
        .exec
        .cold_suspended
        .as_ref()
        .is_none_or(|c| c.caller_frames.is_empty())
    {
        actor.hot.gates &= !gate_bits::SUSPENDED_CONT;
    }

    let origin_slot = dir
        .slot_for_pid(actor.hot.pid)
        .map_or(0, |s| s.native_origin_slot());
    actor.hot.home_tag = HomeTag::Beam;
    actor.hot.pc = parked_beam.call_site.call_pc;
    let old_home = core::mem::replace(&mut actor.exec.home, ExecutionHome::Beam(parked_beam.beam));
    drop_contained(origin_slot, old_home);
    if let Some(cold) = actor.exec.cold_suspended.as_deref_mut() {
        cold.return_trace_frames = parked_beam.return_trace_frames;
        crate::trace_ops::restore_and_rebase_profile_on_exit_native(
            cold,
            &mut actor.exec.heap,
            &parked_beam.saved_profile_currents,
        );
    }

    local_ring.record_local(
        local_seq,
        sched_id,
        actor.hot.pid,
        HomeTag::Beam as u8,
        DescheduleReason::None,
        FlightKind::BoundaryCross,
        actor.hot.reds,
        0,
        now_ns,
    );
    if (actor.hot.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
        && !std::ptr::eq(local_ring, flight_ring)
    {
        flight_ring.record(
            sched_id,
            actor.hot.pid,
            HomeTag::Beam as u8,
            FlightKind::BoundaryCross,
            actor.hot.reds,
            0,
        );
    }

    let step_res = {
        let pid = actor.hot.pid;
        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
            unreachable!()
        };
        let x_window = scratch.xregs.load(&actor.hot.x, &actor.exec.x_ext);
        let active_mod: &CodeModule = if (actor.hot.gates & gate_bits::DEBUG_BREAK) != 0 {
            code_server
                .instrumented_ref_for_mod_id(beam.active_mod_id)
                .or_else(|| code_server.get_by_id(beam.active_mod_id))
                .unwrap_or(&beam.module)
        } else {
            code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module)
        };
        let mut active_id = beam.active_mod_id;
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: pid,
            regs: scratch.xregs.regs(),
            x_window,
            fregs: scratch.fregs,
            pc: &mut actor.hot.pc,
            reductions_left: &mut actor.hot.reds,
            msg_head: &mut actor.hot.msg_head,
            save_cursor: &mut actor.hot.save_cursor,
            heap: &mut actor.exec.heap,
            gc_reductions: &mut actor.exec.gc_reductions,
            mailbox: &mut actor.exec.mailbox,
            cold_suspended: &mut actor.exec.cold_suspended,
            call_frames: &mut beam.call_frames,
            catch_frames: &mut beam.catch_frames,
            saved_words: &mut beam.saved_words,
            young_stack_watermark: &mut beam.young_stack_watermark,
            ic_table: &mut beam.ic_table,
            module: active_mod,
            active_mod_id: &mut active_id,
            code_server: Some(code_server),
            atoms: Some(atoms),
            timer_wheel,
            outbox: scratch.outbox,
        };
        let mut kctx = KernelTurnCtx {
            dir,
            gates: &mut actor.hot.gates,
            trap_exit: &mut actor.hot.trap_exit,
            links: &mut actor.exec.links,
            monitored_by: &actor.exec.monitors,
            events,
            terminate_self: None,
            default_young_cap: scratch.default_young_cap,
            default_old_cap: scratch.default_old_cap,
            total_reds_base: actor.hot.total_reds,
            turn_budget: 0,
            answering_for_rust_home: false,
        };
        let res = crate::beam_ops::apply_native_outcome_to_beam(
            &mut env,
            Some(&mut kctx),
            &parked_beam.call_site,
            outcome,
        );
        let x_win = env.x_window;
        if let Some(term) = kctx.terminate_self {
            *self_term_out = Some(term);
        }
        beam.active_mod_id = active_id;
        if let Some(cur_arc) = code_server.get_arc_by_id(active_id)
            && !Arc::ptr_eq(&beam.module, cur_arc)
        {
            beam.module = Arc::clone(cur_arc);
        }
        scratch
            .xregs
            .save(x_win, &mut actor.hot.x, &mut actor.exec.x_ext);
        actor.hot.y_top = beam.saved_words.len() as u32;
        res
    };

    actor.reclaim_cold_if_quiescent();

    match step_res {
        Ok(_) => TurnOutcome::YIELD,
        Err(out) => out,
    }
}

/// Checks if a completed or faulted `BeamHome` turn returns/unwinds into an outer activation on
/// `ColdSuspendedState::caller_frames` (`gate_bits::SUSPENDED_CONT`). Returns `true` if resumed!
#[allow(clippy::too_many_arguments)]
pub fn try_resume_suspended_continuation(
    sched_id: u16,
    actor: &mut Actor,
    is_fault: bool,
    ret_or_fault_code: u64,
    code_server: &CodeServer,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    scratch: &mut PolyglotTurnScratch<'_>,
) -> bool {
    if (actor.hot.gates & gate_bits::SUSPENDED_CONT) == 0 {
        return false;
    }
    // Non-exception faults (`FAULT_MAX_HEAP_KILLED`, etc.) terminate the actor directly.
    if is_fault && ret_or_fault_code as u32 != FAULT_UNCAUGHT_EXCEPTION {
        return false;
    }

    loop {
        let top_kind = actor
            .exec
            .cold_suspended
            .as_ref()
            .and_then(|c| c.caller_frames.last())
            .map(|act| match act {
                ParkedActivation::Native(n) => (true, n.catch_beam_exceptions),
                ParkedActivation::Beam(_) => (false, true),
            });
        let Some((is_native, catches)) = top_kind else {
            actor.hot.gates &= !gate_bits::SUSPENDED_CONT;
            actor.reclaim_cold_if_quiescent();
            return false;
        };

        if is_fault && is_native && !catches {
            // Unwind past non-catching native frames (`AsyncCtx::apply` / `proc_lib_exit`),
            // retiring their timers, call waits, and thread bridges cleanly.
            let Some(ParkedActivation::Native(mut dropped_native)) = actor
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|c| c.caller_frames.pop())
            else {
                break;
            };
            match &mut dropped_native.native {
                ExecutionHome::RustFuture(fh) => fh.cancel_sleep_timer(timer_wheel),
                ExecutionHome::RustFiber(fib) => fib.cancel_sleep_timer(timer_wheel),
                ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
                _ => {}
            }
            for (target, monitor_ref) in cancel_call_waits_for_activation_in_turn(
                actor,
                dropped_native.activation_id,
                dir,
                timer_wheel,
            ) {
                events.push(KernelTurnEvent::Demonitor {
                    target,
                    monitor_ref,
                });
            }
            let origin_slot = dir
                .slot_for_pid(actor.hot.pid)
                .map_or(0, |s| s.native_origin_slot());
            drop_contained(origin_slot, dropped_native);
            continue;
        }

        if is_native {
            let Some(ParkedActivation::Native(parked_native)) = actor
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|c| c.caller_frames.pop())
            else {
                return false;
            };
            if actor
                .exec
                .cold_suspended
                .as_ref()
                .is_none_or(|c| c.caller_frames.is_empty())
            {
                actor.hot.gates &= !gate_bits::SUSPENDED_CONT;
            }
            let boundary = if is_fault {
                BoundaryOutcome::Caught {
                    class: actor.reg(0),
                    reason: actor.reg(1),
                    stacktrace: actor.reg(2),
                }
            } else {
                BoundaryOutcome::Returned(RawWord(ret_or_fault_code))
            };
            actor.hot.home_tag = parked_native.home_tag;
            actor.exec.home = parked_native.native;
            actor.hot.x.fill(RawWord::nil());
            actor.hot.x_live = 0;
            actor.exec.x_ext = Vec::new_in(OriginAlloc::new()).into_boxed_slice();
            if parked_native.wake_pending {
                actor.cold_mut().active_wake_pending = true;
            }

            local_ring.record_local(
                local_seq,
                sched_id,
                actor.hot.pid,
                actor.hot.home_tag as u8,
                DescheduleReason::None,
                FlightKind::BoundaryCross,
                actor.hot.reds,
                0,
                now_ns,
            );
            if (actor.hot.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
                && !std::ptr::eq(local_ring, flight_ring)
            {
                flight_ring.record(
                    sched_id,
                    actor.hot.pid,
                    actor.hot.home_tag as u8,
                    FlightKind::BoundaryCross,
                    actor.hot.reds,
                    0,
                );
            }

            let origin_slot = dir
                .slot_for_pid(actor.hot.pid)
                .map_or(0, |s| s.native_origin_slot());
            let caught_guard = CaughtDispatch::new();
            let delivered = catch_unwind(AssertUnwindSafe(|| {
                let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                deliver_boundary_to_current_home(actor, boundary, events);
            }));
            if let Err(payload) = delivered {
                let reason = rust_panic_exit_reason(&mut actor.exec.heap, atoms, &*payload);
                dispose_panic_payload(payload);
                actor.set_exit_term(reason);
            }
            drop(caught_guard);
            actor.reclaim_cold_if_quiescent();
            return true;
        }

        // `caller_frames.last()` is `ParkedActivation::Beam` (e.g. a non-catching native frame
        // unwound into an outer BEAM caller, or a tail-called child `BeamHome` returned!).
        let fun_out = if is_fault {
            let class_atom = actor.reg(0).as_atom().unwrap_or(ATOM_ERROR);
            let reason_w = actor.reg(1);
            let trace_w = actor.reg(2);
            let reason_det = DetachedTerm::from_owner(&mut actor.exec.heap, reason_w);
            let trace_det = DetachedTerm::from_owner(&mut actor.exec.heap, trace_w);
            AsyncFunOutcome::Raised {
                class_atom,
                reason: reason_det,
                stacktrace: Some(trace_det),
                error_info_module: None,
            }
        } else {
            AsyncFunOutcome::Returned(DetachedTerm::from_owner(
                &mut actor.exec.heap,
                RawWord(ret_or_fault_code),
            ))
        };
        let mut ignored_self_term = None;
        let sub_out = resume_beam_caller_from_native(
            sched_id,
            actor,
            code_server,
            atoms,
            dir,
            timer_wheel,
            events,
            flight_ring,
            local_ring,
            local_seq,
            now_ns,
            &mut ignored_self_term,
            scratch,
            fun_out,
        );
        match sub_out.view() {
            dreamvm_core_actor::TurnOutcomeView::Yield => return true,
            dreamvm_core_actor::TurnOutcomeView::Completed(v) => {
                // Tail-called outer `BeamHome` also completed — continue unwinding if more frames remain!
                if (actor.hot.gates & gate_bits::SUSPENDED_CONT) == 0 {
                    actor.set_reg(0, v);
                    return false;
                }
                return try_resume_suspended_continuation(
                    sched_id,
                    actor,
                    false,
                    v.0,
                    code_server,
                    atoms,
                    dir,
                    timer_wheel,
                    events,
                    flight_ring,
                    local_ring,
                    local_seq,
                    now_ns,
                    scratch,
                );
            }
            dreamvm_core_actor::TurnOutcomeView::Fault(code) => {
                if code != FAULT_UNCAUGHT_EXCEPTION {
                    return false;
                }
                // Uncaught in this outer `BeamHome` too — loop to check any deeper frame!
                continue;
            }
            _ => return true,
        }
    }

    actor.hot.gates &= !gate_bits::SUSPENDED_CONT;
    actor.reclaim_cold_if_quiescent();
    false
}

fn deliver_boundary_to_current_home(
    actor: &mut Actor,
    boundary: BoundaryOutcome,
    events: &mut Vec<KernelTurnEvent>,
) {
    let pid = actor.hot.pid;
    match &mut actor.exec.home {
        ExecutionHome::RustFuture(fh) => match boundary {
            BoundaryOutcome::Returned(w) => {
                let det = DetachedTerm::from_owner(&mut actor.exec.heap, w);
                fh.deliver_apply_outcome(Ok(det));
            }
            BoundaryOutcome::Caught {
                class,
                reason,
                stacktrace,
            } => {
                let r_det = DetachedTerm::from_owner(&mut actor.exec.heap, reason);
                let st_det = DetachedTerm::from_owner(&mut actor.exec.heap, stacktrace);
                fh.deliver_apply_outcome(Err(CaughtBeamException {
                    class,
                    reason: r_det,
                    stacktrace: st_det,
                }));
            }
        },
        ExecutionHome::RustService(svc) => {
            let mut outbound = Vec::new();
            let mut alias_outbound = Vec::new();
            let step = svc.resume_after_apply(
                pid,
                boundary,
                &mut actor.exec.heap,
                &mut outbound,
                &mut alias_outbound,
            );
            dreamvm_core_actor::flush_monitors(
                &mut actor.exec.cold_suspended,
                svc.take_flushed_monitors(),
            );
            let _ = svc.take_send_names();
            actor.cold_mut().pending_service_step = Some(step);
            for (target, payload) in outbound {
                events.push(KernelTurnEvent::Send { target, payload });
            }
            for (alias_ref, payload) in alias_outbound {
                events.push(KernelTurnEvent::AliasSend {
                    alias_ref,
                    payload,
                    priority: false,
                });
            }
        }
        ExecutionHome::RustFiber(fib) => {
            fib.pending_resume = Some(boundary);
        }
        ExecutionHome::RustThread(th) => {
            let heap = &mut actor.exec.heap;
            th.bridge.push_apply_outcome(match boundary {
                BoundaryOutcome::Returned(w) => Ok(DetachedTerm::from_owner(heap, w)),
                BoundaryOutcome::Caught {
                    class,
                    reason,
                    stacktrace,
                } => Err(CaughtBeamException {
                    class,
                    reason: DetachedTerm::from_owner(heap, reason),
                    stacktrace: DetachedTerm::from_owner(heap, stacktrace),
                }),
            });
        }
        _ => {}
    }
}

fn drain_retired_pending_requests(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
) {
    let mut retired_list = Vec::new();
    if let ExecutionHome::RustFuture(fh) = &mut actor.exec.home {
        retired_list.extend(
            fh.retired_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..),
        );
    }
    if let Some(cold) = actor.exec.cold_suspended.as_mut() {
        for frame in &mut cold.caller_frames {
            if let ParkedActivation::Native(n) = frame
                && let ExecutionHome::RustFuture(fh) = &mut n.native
            {
                retired_list.extend(
                    fh.retired_sink
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .drain(..),
                );
            }
        }
    }
    for req in retired_list {
        if let Some((target, monitor_ref)) =
            retire_cancelled_call_wait_in_turn(actor, req, dir, timer_wheel)
        {
            events.push(KernelTurnEvent::Demonitor {
                target,
                monitor_ref,
            });
        }
    }
}

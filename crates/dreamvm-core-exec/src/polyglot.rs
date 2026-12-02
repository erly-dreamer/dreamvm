//! Scheduler execution glue for the DREAM polyglot Rust process homes
//! (`AsyncFutureHome`, including the external home behind `with_process`, `ServiceHome`,
//! `FiberHome`, and `ThreadHome`), Drop-safe `PendingRequest` retirement, and same-pid Rust -> BEAM
//! `SuspendedContinuation` (`apply` / `apply_caught`).

use core::task::Poll;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_core_actor::{
    ActivePendingCall, Actor, AsyncDriverCommand, BeamHome, BoundaryOutcome, ColdSuspendedState,
    DescheduleReason, DetachedTerm, ExecutionHome, FiberCtx, FiberStep, FlightKind, FlightRing,
    HomeTag, LocalTimerWheel, OriginMonitor, PidSlotDirectory, ProcessEffect, SentTo,
    ServiceTurnStep, SuspendedContinuation, TerminateReport, ThreadOutboundEffect, TurnOutcome,
    alloc_local_ref_on_owner, flush_monitor_down_from_mailbox, gate_bits, rust_panic_exit_reason,
};
use dreamvm_core_code::{CodeModule, CodeServer, FAULT_UNCAUGHT_EXCEPTION};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_ERROR, AtomTable, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};
use dreamvm_resources::native_panic::CaughtDispatch;

use crate::cluster::KernelTurnEvent;

/// Drives one scheduler turn for non-BEAM/non-legacy-`RustAsync` polyglot homes.
///
/// A Rust panic inside the home's callbacks exits only this process, with
/// `{rust_panic, Message}`, as a crashing `gen_server` callback exits its
/// server. Links and monitors observe that reason; the scheduler keeps running.
///
/// A process traced with `send` reports each message the home sent this turn
/// to its tracers, as a BEAM process's `!` does.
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
) -> TurnOutcome {
    // A panic while an apply outcome was delivered selected this exit.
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
    let turn = catch_unwind(AssertUnwindSafe(|| {
        let _caught = CaughtDispatch::new();
        let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        drive_home_turn(
            sched_id,
            actor,
            code_server,
            atoms,
            timer_wheel,
            events,
            flight_ring,
            local_ring,
            local_seq,
            now_ns,
            self_term_out,
            send_traced.then_some(&mut direct_sends),
            &mut named_sends,
        )
    }));
    let outcome = turn.unwrap_or_else(|payload| {
        let panic_det = rust_panic_exit_reason(&mut actor.exec.heap, atoms, &*payload);
        if let Some(frame) = actor
            .exec
            .cold_suspended
            .as_deref()
            .and_then(|c| c.async_fun_beam_stack.last())
            && matches!(actor.exec.home, ExecutionHome::RustFuture(_))
        {
            *frame.outcome_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(dreamvm_core_actor::AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: panic_det,
                });
            return TurnOutcome::completed(RawWord::atom(dreamvm_core_word::ATOM_OK));
        }
        *self_term_out = Some(panic_det);
        TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)
    });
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
                    let dst_pid = dreamvm_core_actor::unpack_alias_ref_id(aref)
                        .map_or(RawWord::NIL, |(sc, sl, _)| RawWord::local_pid(sc, 0, sl));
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

/// Queues a Rust home's send to `to` as its `Send` event, noting the event of
/// a send to a registered name so its trace event can name it.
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

/// Queues a service step's `outbound` sends as its `Send` events, noting those
/// `names` says went to a registered name.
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

/// A same-pid apply a Rust home asked for in this turn.
struct SamePidApply {
    mod_name: String,
    fun_name: String,
    args: Vec<RawWord>,
    catch_exceptions: bool,
    /// Mail the Rust home took but has not received, oldest first; the apply
    /// receives it ahead of the rest of the mailbox.
    unread: Vec<RawWord>,
}

#[allow(clippy::too_many_arguments)]
fn drive_home_turn(
    sched_id: u16,
    actor: &mut Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    self_term_out: &mut Option<DetachedTerm>,
    traced_sends: Option<&mut Vec<(SentTo, DetachedTerm)>>,
    named_sends: &mut Vec<(usize, u32)>,
) -> TurnOutcome {
    let pid = actor.hot.pid;
    let atom_gen_call = atoms.intern("$gen_call");
    let atom_gen_cast = atoms.intern("$gen_cast");
    let mirror_flight = (actor.hot.gates & gate_bits::FLIGHT_ACTIVE_MASK) != 0
        && !std::ptr::eq(local_ring, flight_ring);

    // 1. Retire any `Drop`-cancelled `PendingRequest`s BEFORE inspecting `MailboxQueue`!
    drain_retired_pending_requests(actor, events);

    let mut apply_req: Option<SamePidApply> = None;

    let outcome = match &mut actor.exec.home {
        ExecutionHome::RustFuture(fh) => {
            // 2. Drain unread mailbox entries into either active `PendingRequest`s or `fh.inbound_msgs`.
            while let Some((msg, ctok)) = actor
                .exec
                .mailbox
                .pop_front_with_causal(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            {
                crate::provenance::apply_received_causal_token(
                    &mut actor.hot.gates,
                    &mut actor.exec.cold_suspended,
                    ctok,
                );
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
                if try_match_pending_call_msg(
                    &mut actor.exec.heap,
                    &mut fh.active_calls,
                    msg,
                    events,
                    &mut actor.exec.cold_suspended,
                ) {
                    continue;
                }
                let det = DetachedTerm::from_owner(&mut actor.exec.heap, msg);
                fh.push_inbound_msg(det);
            }

            // 3. Poll the Rust `Future` and process emitted `AsyncDriverCommand`s!
            let poll_res = fh.poll_future();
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
                        cell,
                    } => {
                        let alias_ref = cell.alias_ref;
                        let mon_ref = cell.mon_ref;
                        actor
                            .exec
                            .cold_suspended
                            .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
                            .active_aliases
                            .push(alias_ref);
                        actor
                            .exec
                            .cold_suspended
                            .as_mut()
                            .unwrap()
                            .outbound_monitors
                            .push(OriginMonitor::by_id(mon_ref, target));
                        events.push(KernelTurnEvent::Monitor {
                            target,
                            monitor_ref: mon_ref,
                            named_target_atom: 0,
                        });
                        let req_w = req_payload.materialize_into(&mut actor.exec.heap);
                        let alias_w = alloc_local_ref_on_owner(&mut actor.exec.heap, alias_ref);
                        actor.exec.heap.reserve_young(7);
                        let from_idx = actor.exec.heap.young_top;
                        actor.exec.heap.young[from_idx] = RawWord::tuple_header(2);
                        actor.exec.heap.young[from_idx + 1] = pid;
                        actor.exec.heap.young[from_idx + 2] = alias_w;
                        let from_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, from_idx);
                        let call_idx = from_idx + 3;
                        actor.exec.heap.young[call_idx] = RawWord::tuple_header(3);
                        actor.exec.heap.young[call_idx + 1] = RawWord::atom(atom_gen_call);
                        actor.exec.heap.young[call_idx + 2] = from_tup;
                        actor.exec.heap.young[call_idx + 3] = req_w;
                        actor.exec.heap.young_top = call_idx + 4;
                        let env_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, call_idx);
                        let det = DetachedTerm::from_owner(&mut actor.exec.heap, env_tup);
                        events.push(KernelTurnEvent::Send {
                            target,
                            payload: det,
                        });
                        fh.active_calls.push(ActivePendingCall {
                            alias_ref,
                            mon_ref,
                            target_pid: target,
                            cell,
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
                        let mut raw_args = Vec::with_capacity(args.len());
                        for a in &args {
                            raw_args.push(a.materialize_into(&mut actor.exec.heap));
                        }
                        let unread = fh
                            .take_inbound_msgs()
                            .iter()
                            .map(|m| m.materialize_into(&mut actor.exec.heap))
                            .collect();
                        apply_req = Some(SamePidApply {
                            mod_name,
                            fun_name,
                            args: raw_args,
                            catch_exceptions,
                            unread,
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
                }
            }

            // A same-pid apply's BEAM code may need the actor's wheel timer.
            let slept = fh.settle_sleeps(
                timer_wheel,
                &mut actor.hot.active_timer,
                pid,
                apply_req.is_none(),
            );
            // An external body polls on its caller's executor; it consumes the
            // messages and completions delivered in this turn.
            fh.wake_external();
            match poll_res {
                Poll::Ready(ret_val) => TurnOutcome::completed(ret_val),
                Poll::Pending => {
                    // A scheduler-polled body runs again for what this turn
                    // answered; an external one is woken instead.
                    let repoll =
                        (pdict_answered || slept || fh.has_buffered_inbound()) && !fh.is_external();
                    if apply_req.is_some() || fh.has_pending_apply() || repoll {
                        TurnOutcome::YIELD
                    } else {
                        TurnOutcome::WAITING_RECV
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
            // A step the service returned when it resumed from a same-pid apply
            // runs before its next mailbox message.
            let pending = actor
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|cold| cold.pending_service_step.take());
            let step = if let Some(step) = pending {
                step
            } else {
                let Some((msg, ctok)) = actor
                    .exec
                    .mailbox
                    .pop_front_with_causal(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
                else {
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
                        .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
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
                    .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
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
                    if actor.exec.mailbox.has_unread(actor.hot.msg_head) {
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
                    // A service takes one message per step, so its mail is
                    // still in the mailbox.
                    apply_req = Some(SamePidApply {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                        unread: Vec::new(),
                    });
                    TurnOutcome::YIELD
                }
                ServiceTurnStep::Stop { reason } => {
                    if matches!(reason, DetachedTerm::Immediate(w)
                        if w == RawWord::atom(dreamvm_core_word::ATOM_NORMAL))
                    {
                        TurnOutcome::completed(RawWord::atom(dreamvm_core_word::ATOM_OK))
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
                        TurnOutcome::completed(RawWord::atom(dreamvm_core_word::ATOM_OK))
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
            // A fiber resuming from a same-pid apply takes its outcome, not mail.
            let apply_outcome = actor
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|cold| cold.pending_fiber_outcome.take());
            let next_msg = if apply_outcome.is_some() {
                None
            } else {
                actor
                    .exec
                    .mailbox
                    .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            };
            let mut outbound = Vec::new();
            let step = {
                let mut fctx = FiberCtx {
                    self_pid: pid,
                    heap: &mut actor.exec.heap,
                    cold: &mut actor.exec.cold_suspended,
                    next_message: next_msg,
                    apply_outcome,
                    outbound: &mut outbound,
                    traced_sends,
                };
                fib.resume(&mut fctx)
            };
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
                FiberStep::ApplyBeam {
                    mod_name,
                    fun_name,
                    args,
                    catch_exceptions,
                    unread,
                } => {
                    apply_req = Some(SamePidApply {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                        unread,
                    });
                    TurnOutcome::YIELD
                }
                FiberStep::Done(val) => TurnOutcome::completed(val),
            }
        }
        ExecutionHome::RustThread(th) => {
            while let Some(msg) = actor
                .exec
                .mailbox
                .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            {
                let det = DetachedTerm::from_owner(&mut actor.exec.heap, msg);
                th.bridge.push_to_thread(det);
            }
            let effects = th.bridge.drain_from_thread();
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
                    ThreadOutboundEffect::ApplyBeam {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                        unread,
                    } => {
                        let raw_args = args
                            .iter()
                            .map(|a| a.materialize_into(&mut actor.exec.heap))
                            .collect();
                        // The thread's own stash is older than the messages
                        // this scheduler handed it and it has not taken yet.
                        let unread = unread
                            .into_iter()
                            .chain(th.bridge.take_messages())
                            .map(|m| m.materialize_into(&mut actor.exec.heap))
                            .collect();
                        apply_req = Some(SamePidApply {
                            mod_name,
                            fun_name,
                            args: raw_args,
                            catch_exceptions,
                            unread,
                        });
                    }
                    ThreadOutboundEffect::FinishedOk(ret_det) => {
                        let ret_w = ret_det.materialize_into(&mut actor.exec.heap);
                        return TurnOutcome::completed(ret_w);
                    }
                    ThreadOutboundEffect::FinishedExit(reason_det) => {
                        *self_term_out = Some(reason_det);
                        return TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION);
                    }
                }
            }
            // The thread waits while its apply runs as this process.
            if apply_req.is_some() {
                TurnOutcome::YIELD
            } else {
                TurnOutcome::WAITING_RECV
            }
        }
        ExecutionHome::Beam(_) | ExecutionHome::RustAsync(_) => unreachable!(),
    };

    // Also retire any `PendingRequest`s dropped synchronously *during* `fh.poll_future()`!
    drain_retired_pending_requests(actor, events);

    if apply_req.is_none()
        && matches!(
            outcome.kind,
            dreamvm_core_actor::TurnKind::Yield | dreamvm_core_actor::TurnKind::WaitingRecv
        )
    {
        collect_native_home_young(actor);
    }

    if let Some(SamePidApply {
        mod_name,
        fun_name,
        args,
        catch_exceptions,
        unread,
    }) = apply_req
    {
        actor
            .exec
            .mailbox
            .return_unread(actor.hot.msg_head, &mut actor.hot.save_cursor, &unread);
        return enter_same_pid_beam_apply(
            sched_id,
            actor,
            code_server,
            atoms,
            &mod_name,
            &fun_name,
            &args,
            catch_exceptions,
            flight_ring,
            local_ring,
            local_seq,
            now_ns,
            self_term_out,
        );
    }

    outcome
}

/// Runs a minor collection on a service, thread, or scoped home once its young
/// generation has grown to twice what the previous collection left, and at
/// least to the process's `min_heap_size`.
///
/// These homes keep no heap words between turns (see `ServiceHomeObj`), so the
/// unread mailbox and the process dictionary are their only heap roots. A
/// pending same-pid apply still holds raw argument words, so it defers the
/// collection to a later turn.
fn collect_native_home_young(actor: &mut Actor) {
    if !matches!(
        actor.exec.home,
        ExecutionHome::RustService(_) | ExecutionHome::RustThread(_)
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

/// OTP's default `min_heap_size` in words (`H_DEFAULT_SIZE`, `erl_vm.h`).
const DEFAULT_MIN_HEAP_WORDS: usize = 233;

/// Records a Rust home's `effect` on `actor` and queues its signal.
fn push_process_effect(
    links: &mut Vec<RawWord, OriginAlloc<Processes>>,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    effect: ProcessEffect,
    atoms: &AtomTable,
    events: &mut Vec<KernelTurnEvent>,
) {
    effect.record(links, cold);
    // Distribution carries a monitor of a remote process; only its record is local.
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
            // `exit(Pid, kill)` cannot be trapped.
            let direct_kill = reason.as_atom() == Some(atoms.intern("kill"));
            KernelTurnEvent::Exit {
                target,
                reason,
                direct_kill,
            }
        }
    });
}

/// How a service that `proc_lib` started ends with `reason`: as the
/// `proc_lib:init_p/5` frame ends a process, through `proc_lib:wake_up(
/// '__dreamvm_host', raise_exit, [Reason])`. That frame catches the exit, logs
/// `proc_lib:crash_report/4` for any reason but `normal`, `shutdown` and
/// `{shutdown, _}` with the stack the exit was raised from, and raises it again
/// as the process's exit. `None` when the process has no `'$initial_call'` or
/// `proc_lib` is not loaded.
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
        unread: Vec::new(),
    })
}

/// How a Rust service that stops as a `gen_server` does ends: through
/// `'__dreamvm_host':stop_service/5`, which logs the `{gen_server, terminate}`
/// report (`gen_server:error_info/7`) and exits with the reason, run inside
/// `proc_lib:wake_up/3` when the process is a `proc_lib` child so the crash
/// report follows, as `gen_server:terminate/10` ends inside `proc_lib:init_p/5`.
/// `None` when `logger` is not loaded.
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
            unread: Vec::new(),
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
        unread: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn enter_same_pid_beam_apply(
    sched_id: u16,
    actor: &mut Actor,
    code_server: &CodeServer,
    atoms: &AtomTable,
    mod_name: &str,
    fun_name: &str,
    args: &[RawWord],
    catch_exceptions: bool,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
    self_term_out: &mut Option<DetachedTerm>,
) -> TurnOutcome {
    let mod_atom = atoms.intern(mod_name);
    let fun_atom = atoms.intern(fun_name);
    // No function takes more than `MAX_ARG` (255) arguments, so OTP's `apply`
    // (`beam_common.c`) raises `undef` for a longer list, or `system_limit` once
    // the list outgrows the `MAX_REG - 1` (1023) argument registers.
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
                },
                &mut Vec::new(),
            );
            return TurnOutcome::YIELD;
        }
        *self_term_out = Some(DetachedTerm::immediate(reason));
        return TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION);
    };
    // A one-call module runs `M:F(Args)` through the interpreter's external
    // call, so a same-pid apply resolves as `erlang:apply/3` does: loaded
    // exports, BIF exports, `error_handler` autoload, and `undef` otherwise.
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

    let prev_tag = actor.hot.home_tag;
    actor.hot.home_tag = HomeTag::Beam;
    actor.hot.gates |= gate_bits::SUSPENDED_CONT;
    let prev_home = core::mem::replace(&mut actor.exec.home, ExecutionHome::Beam(beam_home));
    let bkind = match prev_tag {
        HomeTag::RustService => dreamvm_core_actor::BoundaryKind::Service,
        _ => dreamvm_core_actor::BoundaryKind::Import,
    };
    // `proc_lib_exit` and `gen_server_exit` run `proc_lib:wake_up/3` / `__dreamvm_host`
    // as the process's terminal OTP exit frame; suppress synthetic boundary markers from
    // the BEAM stacktrace so `proc_lib:crash_report/4` ends in `proc_lib` as OTP expects.
    let suppress_in_beam_trace = !catch_exceptions
        && ((atoms.eq_str(mod_atom, "proc_lib") && atoms.eq_str(fun_atom, "wake_up"))
            || atoms.eq_str(mod_atom, "__dreamvm_host"));
    let cold = actor.cold_mut();
    cold.boundary_stack
        .push(dreamvm_core_actor::BoundaryMarker {
            mod_atom,
            fun_atom,
            arity,
            kind: bkind,
            home_tag: prev_tag as u8,
            suppress_in_beam_trace,
            _pad: [0; 4],
        });
    cold.suspended_continuations.push(SuspendedContinuation {
        parked_home_tag: prev_tag,
        parked_home: prev_home,
        catch_exceptions,
    });

    TurnOutcome::YIELD
}

/// Checks if a completed or faulted `BeamHome` turn actually returns into a parked same-pid
/// Rust `SuspendedContinuation` (`gate_bits::SUSPENDED_CONT`). Returns `true` if resumed!
#[allow(clippy::too_many_arguments)]
pub fn try_resume_suspended_continuation(
    sched_id: u16,
    actor: &mut Actor,
    is_fault: bool,
    ret_or_fault_code: u64,
    atoms: &AtomTable,
    dir: &PidSlotDirectory,
    events: &mut Vec<KernelTurnEvent>,
    flight_ring: &FlightRing,
    local_ring: &FlightRing,
    local_seq: &mut u64,
    now_ns: u64,
) -> bool {
    if (actor.hot.gates & gate_bits::SUSPENDED_CONT) == 0 {
        return false;
    }
    // A caught apply catches what `try` catches: a BEAM exception. A
    // `max_heap_size` kill, like any other fault, ends the process.
    let is_exception = ret_or_fault_code as u32 == FAULT_UNCAUGHT_EXCEPTION;
    let can_catch = actor
        .exec
        .cold_suspended
        .as_ref()
        .and_then(|c| c.suspended_continuations.last())
        .is_some_and(|sc| !is_fault || (sc.catch_exceptions && is_exception));
    if !can_catch {
        return false;
    }
    let Some(sc) = actor.exec.cold_suspended.as_mut().and_then(|c| {
        let _ = c.boundary_stack.pop();
        c.suspended_continuations.pop()
    }) else {
        return false;
    };
    if actor
        .exec
        .cold_suspended
        .as_ref()
        .is_none_or(|c| c.suspended_continuations.is_empty())
    {
        actor.hot.gates &= !gate_bits::SUSPENDED_CONT;
    }

    let boundary = if is_fault {
        BoundaryOutcome::Caught {
            class: actor.reg(0),
            reason: actor.reg(1),
        }
    } else {
        BoundaryOutcome::Returned(RawWord(ret_or_fault_code))
    };

    actor.hot.home_tag = sc.parked_home_tag;
    actor.exec.home = sc.parked_home;
    if !matches!(actor.exec.home, ExecutionHome::Beam(_)) {
        // A Rust home keeps no X registers beyond the inline ones.
        actor.exec.x_ext = Vec::new_in(OriginAlloc::new()).into_boxed_slice();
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
    let delivered = catch_unwind(AssertUnwindSafe(|| {
        let _caught = CaughtDispatch::new();
        let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        deliver_boundary_to_current_home(actor, boundary, events);
    }));
    if let Err(payload) = delivered {
        let reason = rust_panic_exit_reason(&mut actor.exec.heap, atoms, &*payload);
        actor.set_exit_term(reason);
    }
    true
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
            BoundaryOutcome::Caught { class, reason } => {
                let det = DetachedTerm::from_owner(&mut actor.exec.heap, reason);
                fh.deliver_apply_outcome(Err((class, det)));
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
            // These sends are not traced here; their names must not carry over.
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
        // The fiber takes it on its next turn, which also runs the step it returns.
        ExecutionHome::RustFiber(_) => actor.cold_mut().pending_fiber_outcome = Some(boundary),
        ExecutionHome::RustThread(th) => {
            let heap = &mut actor.exec.heap;
            th.bridge.push_apply_outcome(match boundary {
                BoundaryOutcome::Returned(w) => Ok(DetachedTerm::from_owner(heap, w)),
                BoundaryOutcome::Caught { class, reason } => {
                    Err((class, DetachedTerm::from_owner(heap, reason)))
                }
            });
        }
        ExecutionHome::Beam(_) => {
            if let Some(cold) = actor.exec.cold_suspended.as_mut()
                && let Some(frame) = cold.async_fun_beam_stack.pop()
            {
                let written = frame
                    .outcome_slot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                let resume = match written {
                    Some(dreamvm_core_actor::AsyncFunOutcome::Returned(val)) => {
                        dreamvm_core_actor::AsyncFunResume::Returned {
                            val,
                            is_tail: frame.is_tail,
                            tail_dealloc: frame.tail_dealloc,
                            call_pc: frame.call_pc,
                        }
                    }
                    Some(dreamvm_core_actor::AsyncFunOutcome::Raised { class_atom, reason }) => {
                        dreamvm_core_actor::AsyncFunResume::Raised {
                            class_atom,
                            reason,
                            call_pc: frame.call_pc,
                        }
                    }
                    None => match boundary {
                        BoundaryOutcome::Returned(w) => {
                            dreamvm_core_actor::AsyncFunResume::Returned {
                                val: DetachedTerm::from_owner(&mut actor.exec.heap, w),
                                is_tail: frame.is_tail,
                                tail_dealloc: frame.tail_dealloc,
                                call_pc: frame.call_pc,
                            }
                        }
                        BoundaryOutcome::Caught { class, reason } => {
                            dreamvm_core_actor::AsyncFunResume::Raised {
                                class_atom: class.as_atom().unwrap_or(ATOM_ERROR),
                                reason: DetachedTerm::from_owner(&mut actor.exec.heap, reason),
                                call_pc: frame.call_pc,
                            }
                        }
                    },
                };
                actor.hot.pc = frame.call_pc;
                cold.pending_async_fun_resume = Some(resume);
            }
        }
        _ => {}
    }
}

fn try_match_pending_call_msg(
    heap: &mut dreamvm_core_heap::RegionOwner,
    active_calls: &mut Vec<ActivePendingCall>,
    msg: RawWord,
    events: &mut Vec<KernelTurnEvent>,
    cold: &mut Option<Box<dreamvm_core_actor::ColdSuspendedState, OriginAlloc<Processes>>>,
) -> bool {
    if active_calls.is_empty() || msg.tag() != TAG_TUPLE {
        return false;
    }

    enum CallMatch {
        Reply { call_idx: usize, reply_w: RawWord },
        Down { call_idx: usize, reason_w: RawWord },
    }

    let matched = heap
        .with_turn_read(msg, |read, _| {
            let s = read.space_slice(msg.0);
            let idx = msg.ptr_index();
            let hdr = s.get(idx)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return None;
            }
            let arity = RawWord::header_payload(hdr);
            if arity == 2 {
                let tag_w = *s.get(idx + 1)?;
                if tag_w.tag() != TAG_BOXED {
                    return None;
                }
                let rs = read.space_slice(tag_w.0);
                let ri = tag_w.ptr_index();
                let ref_id =
                    dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0)?;
                let pos = active_calls.iter().position(|c| c.alias_ref == ref_id)?;
                return Some(CallMatch::Reply {
                    call_idx: pos,
                    reply_w: *s.get(idx + 2)?,
                });
            }
            if arity == 5 && s.get(idx + 1)?.as_atom() == Some(ATOM_DOWN) {
                let ref_w = *s.get(idx + 2)?;
                if ref_w.tag() != TAG_BOXED {
                    return None;
                }
                let rs = read.space_slice(ref_w.0);
                let ri = ref_w.ptr_index();
                let ref_id =
                    dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0)?;
                let pos = active_calls.iter().position(|c| c.mon_ref == ref_id)?;
                return Some(CallMatch::Down {
                    call_idx: pos,
                    reason_w: *s.get(idx + 5)?,
                });
            }
            None
        })
        .flatten();

    match matched {
        Some(CallMatch::Reply { call_idx, reply_w }) => {
            let call = active_calls.swap_remove(call_idx);
            let det = DetachedTerm::from_owner(heap, reply_w);
            let _ = call.cell.complete_ok(det);
            if let Some(c) = cold.as_mut() {
                c.outbound_monitors
                    .retain(|m| m.monitor_ref != call.mon_ref);
                c.flushed_monitors.insert(call.mon_ref);
            }
            events.push(KernelTurnEvent::Demonitor {
                target: call.target_pid,
                monitor_ref: call.mon_ref,
            });
            true
        }
        Some(CallMatch::Down { call_idx, reason_w }) => {
            let call = active_calls.swap_remove(call_idx);
            let det = DetachedTerm::from_owner(heap, reason_w);
            let _ = call.cell.complete_down(det);
            if let Some(c) = cold.as_mut() {
                c.active_aliases.retain(|&r| r != call.alias_ref);
                c.outbound_monitors
                    .retain(|m| m.monitor_ref != call.mon_ref);
            }
            true
        }
        None => false,
    }
}

fn flush_alias_reply_from_mailbox(actor: &mut Actor, alias_ref: u64) {
    let start = actor.hot.msg_head as usize;
    for abs_idx in start..actor.exec.mailbox.entries.len() {
        let msg = actor.exec.mailbox.entries[abs_idx];
        if msg.tag() != TAG_TUPLE {
            continue;
        }
        let is_match = actor
            .exec
            .heap
            .with_turn_read(msg, |read, _| {
                let s = read.space_slice(msg.0);
                let idx = msg.ptr_index();
                let hdr = s.get(idx)?.0;
                if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
                    return Some(false);
                }
                let tag_w = *s.get(idx + 1)?;
                if tag_w.tag() != TAG_BOXED {
                    return Some(false);
                }
                let rs = read.space_slice(tag_w.0);
                let ri = tag_w.ptr_index();
                Some(
                    dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0)
                        == Some(alias_ref),
                )
            })
            .flatten()
            .unwrap_or(false);
        if is_match {
            let mut cur = (abs_idx - start) as u32;
            actor
                .exec
                .mailbox
                .remove_at_cursor(&mut actor.hot.msg_head, &mut cur);
            break;
        }
    }
}

fn drain_retired_pending_requests(actor: &mut Actor, events: &mut Vec<KernelTurnEvent>) {
    let retired_list = if let ExecutionHome::RustFuture(fh) = &mut actor.exec.home {
        let list: Vec<_> = fh.retired_sink.lock().unwrap().drain(..).collect();
        for r in &list {
            fh.active_calls.retain(|c| c.alias_ref != r.alias_ref);
        }
        list
    } else {
        Vec::new()
    };
    for r in retired_list {
        let _ = actor.deactivate_alias(r.alias_ref);
        let _ = actor.remove_outbound_monitor(r.mon_ref);
        actor.mark_monitor_flushed(r.mon_ref);
        let _ = flush_monitor_down_from_mailbox(actor, r.mon_ref);
        flush_alias_reply_from_mailbox(actor, r.alias_ref);
        events.push(KernelTurnEvent::Demonitor {
            target: r.target_pid,
            monitor_ref: r.mon_ref,
        });
    }
}

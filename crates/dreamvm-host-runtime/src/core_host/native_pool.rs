//! Pure-Rust multi-scheduler actor pool built directly on `dreamvm-core-actor`
//! (`PidSlotDirectory`, `Actor`, `LocalTimerWheel`, `SignalEnvelope`, and
//! `OriginAlloc<Processes>`).
//!
//! Compiles in both `native-processes` (zero BEAM bytecode/JIT/code-server
//! dependencies) and `beam` builds, driving all 5 polyglot Rust process homes
//! (`RustFuture`, `RustService`, `RustFiber`, `RustThread`, and `RustScoped`)
//! with deterministic `CoreResourceOwnerRegistry` owner-down sweeps.

use core::task::Poll;
use std::collections::HashMap;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dreamvm_core_actor::{
    ALIAS_REF_FLAG, ActivePendingCall, Actor, ActorStatus, AsyncDriverCommand, AsyncFutureHome,
    AsyncHandle, ColdSuspendedState, DetachedTerm, ExecutionHome, FiberCoroutine, FiberCtx,
    FiberStep, HomeTag, LocalTimerWheel, MigrationError, PendingSpawn, PidSlotDirectory,
    ProcessEffect, ScopedOutbound, ServiceHome, ServiceHomeObj, ServiceTurnStep, SignalEnvelope,
    SignalFoldResult, SpawnMemOpts, SpawnRefusal, SpawnTarget, ThreadBridge, ThreadCtx,
    ThreadOutboundEffect, ThreadTierPool, TimerToken, TurnKind, TurnOutcome, TypedGenServer,
    alloc_local_ref_on_owner, flush_monitor_down_from_mailbox, fold_signal_into_actor,
    rust_panic_exit_reason,
};
use dreamvm_core_heap::region::ensure_proc_vec_space;
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_NORMAL, ATOM_OK, AtomTable, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwnerRegistry};
use dreamvm_resources::native_panic::CaughtDispatch;

/// The `trap_exit` bit of `PidSlot::proc_flags_bits`, from its owning layout.
const TRAP_EXIT_FLAG: u32 = dreamvm_core_actor::pack_proc_flags(true, false, None);

const FAULT_EXIT: u32 = 1;

/// Completion record captured when an actor in [`NativeActorPool`] terminates.
#[derive(Clone, Debug)]
pub struct NativeCompletedRecord {
    /// Terminated actor immediate PID.
    pub pid: RawWord,
    /// Whether the actor exited normally (`:normal` / `:ok`) vs abnormally.
    pub normal: bool,
    /// Detached exit reason or return value.
    pub value: DetachedTerm,
}

enum LocalTurnEvent {
    Send {
        target: RawWord,
        payload: DetachedTerm,
    },
    AliasSend {
        alias_ref: u64,
        payload: DetachedTerm,
    },
    Effect(ProcessEffect),
}

struct NativeShardState {
    sched_id: u16,
    dir: Arc<PidSlotDirectory>,
    atoms: Arc<AtomTable>,
    owners: Arc<CoreResourceOwnerRegistry>,
    results: Arc<Mutex<HashMap<u64, NativeCompletedRecord>>>,
    slots: Vec<Option<Actor>>,
    timer_wheel: LocalTimerWheel,
    rr_cursor: usize,
    drained_spawns: Vec<PendingSpawn, OriginAlloc<Processes>>,
    drained_signals: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    expired_timers: Vec<RawWord>,
}

impl NativeShardState {
    fn new(
        sched_id: u16,
        dir: Arc<PidSlotDirectory>,
        atoms: Arc<AtomTable>,
        owners: Arc<CoreResourceOwnerRegistry>,
        results: Arc<Mutex<HashMap<u64, NativeCompletedRecord>>>,
    ) -> Self {
        Self {
            sched_id,
            dir,
            atoms,
            owners,
            results,
            slots: Vec::with_capacity(64),
            timer_wheel: LocalTimerWheel::new(0),
            rr_cursor: 0,
            drained_spawns: Vec::new_in(OriginAlloc::new()),
            drained_signals: Vec::new_in(OriginAlloc::new()),
            expired_timers: Vec::new(),
        }
    }

    fn ensure_slot(&mut self, slot_idx: u32) {
        let needed = (slot_idx as usize) + 1;
        if self.slots.len() < needed {
            self.slots.resize_with(needed, || None);
        }
    }

    fn has_work(&self) -> bool {
        if let Some(shard_dir) = self.dir.shards.get(self.sched_id as usize)
            && shard_dir.has_pending_spawns()
        {
            return true;
        }
        for (idx, slot) in self.slots.iter().enumerate() {
            let Some(actor) = slot.as_ref() else {
                continue;
            };
            if actor.hot.status == ActorStatus::Runnable {
                return true;
            }
            if let Some(ps) = self
                .dir
                .shards
                .get(self.sched_id as usize)
                .and_then(|sh| sh.slot_arc(idx as u32))
                && (ps.has_pending_signals() || ps.is_killed())
            {
                return true;
            }
        }
        false
    }

    fn advance_timers_to(&mut self, now_ms: u64) {
        self.expired_timers.clear();
        self.timer_wheel
            .advance_to(now_ms, &mut self.expired_timers);
        let expired = core::mem::take(&mut self.expired_timers);
        for &pid in &expired {
            if let Some((sc, generation, slot_idx)) = pid.as_pid()
                && sc == self.sched_id
                && let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                && actor.hot.pid.as_pid().map(|(_, g, _)| g) == Some(generation)
            {
                actor.hot.active_timer = TimerToken::NONE;
                if let ExecutionHome::RustFuture(fh) = &mut actor.exec.home {
                    fh.notify_timer_fired();
                }
                actor.hot.status = ActorStatus::Runnable;
            }
        }
        let mut reuse = expired;
        reuse.clear();
        self.expired_timers = reuse;
    }

    fn drain_spawns_and_signals(&mut self) {
        if let Some(shard_dir) = self.dir.shards.get(self.sched_id as usize) {
            self.drained_spawns.clear();
            shard_dir.drain_spawns(&mut self.drained_spawns);
            let spawns =
                core::mem::replace(&mut self.drained_spawns, Vec::new_in(OriginAlloc::new()));
            for req in spawns {
                self.install_pending_spawn(req);
            }
        }

        let len = self.slots.len();
        for slot_idx in 0..len {
            let Some(actor_pid) = self
                .slots
                .get(slot_idx)
                .and_then(|s| s.as_ref().map(|a| a.hot.pid))
            else {
                continue;
            };
            let Some(ps) = self
                .dir
                .shards
                .get(self.sched_id as usize)
                .and_then(|sh| sh.slot_arc(slot_idx as u32))
            else {
                continue;
            };
            self.drained_signals.clear();
            ps.drain_into(&mut self.drained_signals);
            let killed_flag = ps.is_killed();
            if self.drained_signals.is_empty() && !killed_flag {
                continue;
            }
            let signals =
                core::mem::replace(&mut self.drained_signals, Vec::new_in(OriginAlloc::new()));
            let mut term_reason: Option<DetachedTerm> = None;
            for sig in signals {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    if matches!(sig, SignalEnvelope::PollHome) {
                        actor.hot.status = ActorStatus::Runnable;
                        continue;
                    }
                    match fold_signal_into_actor(actor, sig, &self.dir, &mut self.timer_wheel) {
                        SignalFoldResult::KeepRunning { woke } => {
                            if woke
                                || matches!(
                                    actor.exec.home,
                                    ExecutionHome::RustFuture(_)
                                        | ExecutionHome::RustThread(_)
                                        | ExecutionHome::RustScoped(_)
                                )
                            {
                                actor.hot.status = ActorStatus::Runnable;
                            }
                        }
                        SignalFoldResult::Terminate { reason } => {
                            term_reason = Some(reason);
                            break;
                        }
                    }
                }
            }
            if term_reason.is_none() && killed_flag {
                term_reason = Some(DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed)));
            }
            if let Some(reason) = term_reason {
                self.terminate_slot(slot_idx, actor_pid, false, reason);
            }
        }
    }

    fn install_pending_spawn(&mut self, req: PendingSpawn) {
        if !self.dir.is_alive(req.pid) {
            return;
        }
        self.ensure_slot(req.slot_idx);
        let actor = match req.target {
            SpawnTarget::RustHome(body) => {
                Actor::new_rust_async(req.pid, body, req.young_cap, req.old_cap)
            }
            SpawnTarget::RustFuture(fh) => Actor::new_with_home(
                req.pid,
                HomeTag::RustAsync,
                ExecutionHome::RustFuture(fh),
                req.young_cap,
                req.old_cap,
            ),
            SpawnTarget::RustService(svc) => Actor::new_with_home(
                req.pid,
                HomeTag::RustService,
                ExecutionHome::RustService(svc),
                req.young_cap,
                req.old_cap,
            ),
            SpawnTarget::RustFiber(coro) => Actor::new_with_home(
                req.pid,
                HomeTag::RustFiber,
                ExecutionHome::RustFiber(coro),
                req.young_cap,
                req.old_cap,
            ),
            SpawnTarget::RustThread(bridge) => Actor::new_with_home(
                req.pid,
                HomeTag::RustThread,
                ExecutionHome::RustThread(Box::new(dreamvm_core_actor::ThreadHomeHandle {
                    bridge,
                })),
                req.young_cap,
                req.old_cap,
            ),
            SpawnTarget::RustScoped(bridge) => Actor::new_with_home(
                req.pid,
                HomeTag::RustWithProcess,
                ExecutionHome::RustScoped(Box::new(dreamvm_core_actor::ScopedHomeHandle {
                    bridge,
                })),
                req.young_cap,
                req.old_cap,
            ),
            #[allow(unreachable_patterns)]
            _ => {
                self.dir.release_pid(req.pid);
                return;
            }
        };
        self.slots[req.slot_idx as usize] = Some(actor);
        if let Some(parent_pid) = req.initial_link {
            if let Some(Some(a)) = self.slots.get_mut(req.slot_idx as usize) {
                a.exec.links.push(parent_pid);
            }
            let _ = self
                .dir
                .send_signal(parent_pid, SignalEnvelope::Link { from: req.pid });
        }
        if let Some(mon) = req.initial_monitor
            && let Some(Some(a)) = self.slots.get_mut(req.slot_idx as usize)
        {
            a.exec.monitors.push(mon);
        }
    }

    /// Sends the signal for a Rust home's link, monitor, or exit `effect`.
    fn signal_process_effect(&self, actor_pid: RawWord, effect: ProcessEffect) {
        let noproc = || DetachedTerm::immediate(RawWord::atom(self.dir.atom_noproc));
        match effect {
            ProcessEffect::Link { target } => {
                if !self
                    .dir
                    .send_signal(target, SignalEnvelope::Link { from: actor_pid })
                {
                    let _ = self.dir.send_signal(
                        actor_pid,
                        SignalEnvelope::Exit {
                            from: target,
                            reason: noproc(),
                            linked: true,
                            direct_kill: false,
                        },
                    );
                }
            }
            ProcessEffect::Unlink { target } => {
                let _ = self.dir.send_signal(
                    target,
                    SignalEnvelope::Unlink {
                        from: actor_pid,
                        unlink_id: 0,
                    },
                );
            }
            ProcessEffect::Monitor {
                target,
                monitor_ref,
            } => {
                if !self.dir.send_signal(
                    target,
                    SignalEnvelope::Monitor {
                        observer: actor_pid,
                        monitor_ref,
                        named_target_atom: 0,
                    },
                ) {
                    let _ = self.dir.send_signal(
                        actor_pid,
                        SignalEnvelope::Down {
                            monitor_ref,
                            dead_pid: target,
                            named_target_atom: 0,
                            reason: noproc(),
                        },
                    );
                }
            }
            ProcessEffect::Demonitor {
                target,
                monitor_ref,
            } => {
                let _ = self.dir.send_signal(
                    target,
                    SignalEnvelope::Demonitor {
                        observer: actor_pid,
                        monitor_ref,
                    },
                );
            }
            ProcessEffect::Exit { target, reason } => {
                // `exit(Pid, kill)` cannot be trapped.
                let direct_kill = reason.as_atom() == Some(self.atoms.intern("kill"));
                let _ = self.dir.send_signal(
                    target,
                    SignalEnvelope::Exit {
                        from: actor_pid,
                        reason,
                        linked: false,
                        direct_kill,
                    },
                );
            }
        }
    }

    fn step_one_turn(&mut self) -> bool {
        self.drain_spawns_and_signals();
        let len = self.slots.len();
        if len == 0 {
            return false;
        }
        let mut chosen: Option<usize> = None;
        for offset in 0..len {
            let idx = (self.rr_cursor + offset) % len;
            if self
                .slots
                .get(idx)
                .and_then(Option::as_ref)
                .is_some_and(|a| a.hot.status == ActorStatus::Runnable)
            {
                chosen = Some(idx);
                self.rr_cursor = (idx + 1) % len;
                break;
            }
        }
        let Some(slot_idx) = chosen else {
            return false;
        };

        let mut events = Vec::new();
        let mut self_term_out: Option<DetachedTerm> = None;
        let (actor_pid, outcome) = {
            let Some(Some(actor)) = self.slots.get_mut(slot_idx) else {
                return false;
            };
            let pid = actor.hot.pid;
            let out = poll_native_home_turn(
                actor,
                &self.atoms,
                &mut self.timer_wheel,
                &mut events,
                &mut self_term_out,
            );
            // Publish `trap_exit` for directory readers such as `link/1`.
            let trap_bit = u32::from(actor.hot.trap_exit);
            if let Some((shard, _, slot)) = pid.as_pid()
                && let Some(published) = self
                    .dir
                    .shards
                    .get(shard as usize)
                    .and_then(|sh| sh.slot_arc(slot))
            {
                if trap_bit != 0 {
                    published
                        .proc_flags_bits
                        .fetch_or(TRAP_EXIT_FLAG, Ordering::Release);
                } else {
                    published
                        .proc_flags_bits
                        .fetch_and(!TRAP_EXIT_FLAG, Ordering::Release);
                }
            }
            (pid, out)
        };

        for ev in events {
            match ev {
                LocalTurnEvent::Send { target, payload } => {
                    let _ = self.dir.send_signal(
                        target,
                        SignalEnvelope::Message {
                            from: actor_pid,
                            payload,
                        },
                    );
                }
                LocalTurnEvent::AliasSend { alias_ref, payload } => {
                    let _ = self.dir.send_alias_reply(actor_pid, alias_ref, payload);
                }
                LocalTurnEvent::Effect(effect) => self.signal_process_effect(actor_pid, effect),
            }
        }

        match outcome.kind {
            TurnKind::Completed => {
                let det = if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    DetachedTerm::from_owner(&mut actor.exec.heap, RawWord(outcome.payload))
                } else {
                    DetachedTerm::immediate(RawWord(outcome.payload))
                };
                self.terminate_slot(slot_idx, actor_pid, true, det);
            }
            TurnKind::Fault => {
                let reason = self_term_out.unwrap_or_else(|| {
                    DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed))
                });
                self.terminate_slot(slot_idx, actor_pid, false, reason);
            }
            TurnKind::Yield | TurnKind::Trap => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    actor.hot.status = ActorStatus::Runnable;
                }
            }
            TurnKind::WaitingRecv => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    if actor.exec.mailbox.has_unread(actor.hot.msg_head) {
                        actor.hot.status = ActorStatus::Runnable;
                    } else {
                        actor.hot.status = ActorStatus::WaitingRecv;
                    }
                }
            }
            TurnKind::WaitingTimer => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    actor.hot.active_timer = TimerToken(outcome.payload);
                    actor.hot.status = ActorStatus::WaitingTimer;
                }
            }
        }
        true
    }

    fn terminate_slot(
        &mut self,
        slot_idx: usize,
        actor_pid: RawWord,
        normal: bool,
        value_or_reason: DetachedTerm,
    ) {
        let Some(mut actor) = self.slots.get_mut(slot_idx).and_then(Option::take) else {
            self.dir.release_pid(actor_pid);
            return;
        };
        if actor.hot.active_timer.is_some() {
            let _ = self.timer_wheel.cancel(actor.hot.active_timer);
            actor.hot.active_timer = TimerToken::NONE;
        }
        match &actor.exec.home {
            ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
            ExecutionHome::RustScoped(sc) => sc.bridge.mark_dead(),
            _ => {}
        }
        if let Some(core_pid) = CorePid::from_raw(actor_pid) {
            let _ = self.owners.fire_owner_down(core_pid);
        }

        let exit_signal_reason = if normal {
            DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL))
        } else {
            value_or_reason.clone()
        };

        let links = core::mem::replace(&mut actor.exec.links, Vec::new_in(OriginAlloc::new()));
        let monitors =
            core::mem::replace(&mut actor.exec.monitors, Vec::new_in(OriginAlloc::new()));
        let outbound_monitors = actor
            .exec
            .cold_suspended
            .as_mut()
            .map(|c| core::mem::replace(&mut c.outbound_monitors, Vec::new_in(OriginAlloc::new())))
            .unwrap_or_else(|| Vec::new_in(OriginAlloc::new()));

        for (mon_ref, target_pid) in outbound_monitors {
            let _ = self.dir.send_signal(
                target_pid,
                SignalEnvelope::Demonitor {
                    observer: actor_pid,
                    monitor_ref: mon_ref,
                },
            );
        }
        for linked_pid in links {
            let _ = self.dir.send_signal(
                linked_pid,
                SignalEnvelope::Exit {
                    from: actor_pid,
                    reason: exit_signal_reason.clone(),
                    linked: true,
                    direct_kill: false,
                },
            );
        }
        for mon in monitors {
            let _ = self.dir.send_signal(
                mon.observer_pid,
                SignalEnvelope::Down {
                    monitor_ref: mon.monitor_ref,
                    dead_pid: actor_pid,
                    named_target_atom: mon.named_target_atom,
                    reason: exit_signal_reason.clone(),
                },
            );
        }

        self.results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                actor_pid.0,
                NativeCompletedRecord {
                    pid: actor_pid,
                    normal,
                    value: value_or_reason,
                },
            );

        drop(actor);
        self.dir.release_pid(actor_pid);
    }
}

/// Drives one turn of a Rust home. A panic in its callbacks exits only this
/// process with `{rust_panic, Message}`; the scheduler thread keeps running.
fn poll_native_home_turn(
    actor: &mut Actor,
    atoms: &AtomTable,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<LocalTurnEvent>,
    self_term_out: &mut Option<DetachedTerm>,
) -> TurnOutcome {
    let turn = catch_unwind(AssertUnwindSafe(|| {
        let _caught = CaughtDispatch::new();
        drive_home_turn(actor, atoms, timer_wheel, events, self_term_out)
    }));
    turn.unwrap_or_else(|payload| {
        *self_term_out = Some(rust_panic_exit_reason(
            &mut actor.exec.heap,
            atoms,
            &*payload,
        ));
        TurnOutcome::fault(FAULT_EXIT)
    })
}

fn drive_home_turn(
    actor: &mut Actor,
    atoms: &AtomTable,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<LocalTurnEvent>,
    self_term_out: &mut Option<DetachedTerm>,
) -> TurnOutcome {
    let pid = actor.hot.pid;
    let atom_gen_call = atoms.intern("$gen_call");
    let atom_gen_cast = atoms.intern("$gen_cast");

    drain_retired_requests(actor, events);

    let mut outcome = match &mut actor.exec.home {
        ExecutionHome::RustFuture(fh) => {
            while let Some(msg) = actor
                .exec
                .mailbox
                .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            {
                if try_match_pending_call(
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

            let poll_res = fh.poll_future();
            let cmds = fh.drain_commands();
            let mut scheduled_timer: Option<u64> = None;
            for cmd in cmds {
                match cmd {
                    AsyncDriverCommand::Send { target, payload } => {
                        events.push(LocalTurnEvent::Send { target, payload });
                    }
                    AsyncDriverCommand::Effect(effect) => {
                        effect.record(&mut actor.exec.links, &mut actor.exec.cold_suspended);
                        events.push(LocalTurnEvent::Effect(effect));
                    }
                    AsyncDriverCommand::StartCall {
                        target,
                        req_payload,
                        cell,
                    } => {
                        let alias_ref = cell.alias_ref;
                        let mon_ref = cell.mon_ref;
                        let cold = actor
                            .exec
                            .cold_suspended
                            .get_or_insert_with(ColdSuspendedState::new_empty);
                        cold.active_aliases.push(alias_ref);
                        cold.outbound_monitors.push((mon_ref, target));
                        events.push(LocalTurnEvent::Effect(ProcessEffect::Monitor {
                            target,
                            monitor_ref: mon_ref,
                        }));
                        let req_w = req_payload.materialize_into(&mut actor.exec.heap);
                        let alias_w = alloc_local_ref_on_owner(&mut actor.exec.heap, alias_ref);
                        ensure_proc_vec_space(
                            &mut actor.exec.heap.young,
                            actor.exec.heap.young_top,
                            7,
                        );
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
                        events.push(LocalTurnEvent::Send {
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
                        if mod_name == "__dreamvm_host" {
                            if fun_name == "set_trap_exit"
                                && let Some(val_det) = args.first()
                            {
                                let prev = actor.hot.trap_exit;
                                let enabled =
                                    val_det.as_atom() == Some(dreamvm_core_word::ATOM_TRUE);
                                actor.hot.trap_exit = enabled;
                                let prev_w = RawWord::atom(if prev {
                                    dreamvm_core_word::ATOM_TRUE
                                } else {
                                    dreamvm_core_word::ATOM_FALSE
                                });
                                fh.deliver_apply_outcome(Ok(DetachedTerm::immediate(prev_w)));
                                continue;
                            }
                            if fun_name == "raise_exit"
                                && let Some(reason_det) = args.first()
                            {
                                *self_term_out = Some(reason_det.clone());
                                return TurnOutcome::fault(FAULT_EXIT);
                            }
                        }
                        let undef_atom = atoms.intern("undef");
                        let err_atom = atoms.intern("error");
                        if catch_exceptions {
                            fh.deliver_apply_outcome(Err((
                                RawWord::atom(err_atom),
                                DetachedTerm::immediate(RawWord::atom(undef_atom)),
                            )));
                        } else {
                            *self_term_out =
                                Some(DetachedTerm::immediate(RawWord::atom(undef_atom)));
                            return TurnOutcome::fault(FAULT_EXIT);
                        }
                    }
                    AsyncDriverCommand::SleepMs(ms) => {
                        let tok = timer_wheel.schedule(ms, pid.0);
                        scheduled_timer = Some(tok.0);
                    }
                }
            }
            match poll_res {
                Poll::Ready(ret_val) => TurnOutcome::completed(ret_val),
                Poll::Pending => {
                    if let Some(tok_raw) = scheduled_timer {
                        TurnOutcome::waiting_timer(tok_raw)
                    } else if fh.has_buffered_inbound() {
                        TurnOutcome::YIELD
                    } else {
                        TurnOutcome::WAITING_RECV
                    }
                }
            }
        }
        ExecutionHome::RustService(svc) => {
            let Some(msg) = actor
                .exec
                .mailbox
                .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            else {
                return TurnOutcome::WAITING_RECV;
            };
            let mut outbound = Vec::new();
            let mut alias_outbound = Vec::new();
            let step = svc.step_message(
                pid,
                msg,
                atom_gen_call,
                atom_gen_cast,
                &mut actor.exec.heap,
                &mut outbound,
                &mut alias_outbound,
            );
            for (target, payload) in outbound {
                events.push(LocalTurnEvent::Send { target, payload });
            }
            for (alias_ref, payload) in alias_outbound {
                events.push(LocalTurnEvent::AliasSend { alias_ref, payload });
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
                    catch_exceptions, ..
                } => {
                    let undef_atom = atoms.intern("undef");
                    if catch_exceptions {
                        TurnOutcome::YIELD
                    } else {
                        *self_term_out = Some(DetachedTerm::immediate(RawWord::atom(undef_atom)));
                        TurnOutcome::fault(FAULT_EXIT)
                    }
                }
                ServiceTurnStep::Stop { reason } => {
                    if matches!(reason, DetachedTerm::Immediate(w) if w == RawWord::atom(ATOM_NORMAL))
                    {
                        TurnOutcome::completed(RawWord::atom(ATOM_OK))
                    } else {
                        *self_term_out = Some(reason);
                        TurnOutcome::fault(FAULT_EXIT)
                    }
                }
            }
        }
        ExecutionHome::RustFiber(fib) => {
            let next_msg = actor
                .exec
                .mailbox
                .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor);
            let mut outbound = Vec::new();
            let step = {
                let mut fctx = FiberCtx {
                    self_pid: pid,
                    heap: &mut actor.exec.heap,
                    next_message: next_msg,
                    apply_outcome: None,
                    outbound: &mut outbound,
                };
                fib.resume(&mut fctx)
            };
            for (target, payload) in outbound {
                events.push(LocalTurnEvent::Send { target, payload });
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
                } => {
                    if mod_name == "__dreamvm_host" {
                        if fun_name == "set_trap_exit"
                            && let Some(&val) = args.first()
                        {
                            let prev = actor.hot.trap_exit;
                            actor.hot.trap_exit =
                                val == RawWord::atom(dreamvm_core_word::ATOM_TRUE);
                            let prev_w = RawWord::atom(if prev {
                                dreamvm_core_word::ATOM_TRUE
                            } else {
                                dreamvm_core_word::ATOM_FALSE
                            });
                            let mut outbound2 = Vec::new();
                            let mut fctx2 = FiberCtx {
                                self_pid: pid,
                                heap: &mut actor.exec.heap,
                                next_message: None,
                                apply_outcome: Some(dreamvm_core_actor::BoundaryOutcome::Returned(
                                    prev_w,
                                )),
                                outbound: &mut outbound2,
                            };
                            let next_step = fib.resume(&mut fctx2);
                            for (target, payload) in outbound2 {
                                events.push(LocalTurnEvent::Send { target, payload });
                            }
                            return match next_step {
                                FiberStep::Done(val) => TurnOutcome::completed(val),
                                _ => TurnOutcome::YIELD,
                            };
                        }
                        if fun_name == "raise_exit"
                            && let Some(&reason_w) = args.first()
                        {
                            *self_term_out =
                                Some(DetachedTerm::from_owner(&mut actor.exec.heap, reason_w));
                            return TurnOutcome::fault(FAULT_EXIT);
                        }
                    }
                    if catch_exceptions {
                        let undef_atom = atoms.intern("undef");
                        let err_atom = atoms.intern("error");
                        let mut outbound2 = Vec::new();
                        let mut fctx2 = FiberCtx {
                            self_pid: pid,
                            heap: &mut actor.exec.heap,
                            next_message: None,
                            apply_outcome: Some(dreamvm_core_actor::BoundaryOutcome::Caught {
                                class: RawWord::atom(err_atom),
                                reason: RawWord::atom(undef_atom),
                            }),
                            outbound: &mut outbound2,
                        };
                        let next_step = fib.resume(&mut fctx2);
                        for (target, payload) in outbound2 {
                            events.push(LocalTurnEvent::Send { target, payload });
                        }
                        return match next_step {
                            FiberStep::Done(val) => TurnOutcome::completed(val),
                            _ => TurnOutcome::YIELD,
                        };
                    }
                    let undef_atom = atoms.intern("undef");
                    *self_term_out = Some(DetachedTerm::immediate(RawWord::atom(undef_atom)));
                    TurnOutcome::fault(FAULT_EXIT)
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
            for eff in th.bridge.drain_from_thread() {
                match eff {
                    ThreadOutboundEffect::Send { target, payload } => {
                        events.push(LocalTurnEvent::Send { target, payload });
                    }
                    ThreadOutboundEffect::Effect(effect) => {
                        effect.record(&mut actor.exec.links, &mut actor.exec.cold_suspended);
                        events.push(LocalTurnEvent::Effect(effect));
                    }
                    ThreadOutboundEffect::FinishedOk(ret_det) => {
                        let ret_w = ret_det.materialize_into(&mut actor.exec.heap);
                        return TurnOutcome::completed(ret_w);
                    }
                    ThreadOutboundEffect::FinishedExit(reason_det) => {
                        *self_term_out = Some(reason_det);
                        return TurnOutcome::fault(FAULT_EXIT);
                    }
                }
            }
            TurnOutcome::WAITING_RECV
        }
        ExecutionHome::RustScoped(sc) => {
            while let Some(msg) = actor
                .exec
                .mailbox
                .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            {
                let det = DetachedTerm::from_owner(&mut actor.exec.heap, msg);
                sc.bridge.push_inbound(det);
            }
            for eff in sc.bridge.drain_outbound() {
                match eff {
                    ScopedOutbound::Send { target, payload } => {
                        events.push(LocalTurnEvent::Send { target, payload });
                    }
                    ScopedOutbound::AliasSend { alias_ref, payload } => {
                        events.push(LocalTurnEvent::AliasSend { alias_ref, payload });
                    }
                    ScopedOutbound::Effect(effect) => {
                        effect.record(&mut actor.exec.links, &mut actor.exec.cold_suspended);
                        events.push(LocalTurnEvent::Effect(effect));
                    }
                    ScopedOutbound::CloseNormal(ret_det) => {
                        let ret_w = ret_det.materialize_into(&mut actor.exec.heap);
                        return TurnOutcome::completed(ret_w);
                    }
                    ScopedOutbound::AbortKilled => {
                        let killed_atom = atoms.intern("killed");
                        *self_term_out = Some(DetachedTerm::immediate(RawWord::atom(killed_atom)));
                        return TurnOutcome::fault(FAULT_EXIT);
                    }
                }
            }
            TurnOutcome::WAITING_RECV
        }
        ExecutionHome::RustAsync(body) => {
            let mut outbox = Vec::new();
            let poll = {
                let mut ctx = dreamvm_core_actor::AsyncTurnCtx {
                    pid,
                    reply_alias_token: actor.hot.reply_alias_token,
                    msg_head: &mut actor.hot.msg_head,
                    save_cursor: &mut actor.hot.save_cursor,
                    mailbox: &mut actor.exec.mailbox,
                    heap: &mut actor.exec.heap,
                    timer_wheel,
                    outbox: &mut outbox,
                };
                body.poll_turn(&mut ctx)
            };
            for msg in outbox {
                let det = DetachedTerm::from_owner(&mut actor.exec.heap, msg.payload);
                events.push(LocalTurnEvent::Send {
                    target: msg.target_pid,
                    payload: det,
                });
            }
            match poll {
                dreamvm_core_actor::AsyncPoll::Ready(w) => TurnOutcome::completed(w),
                dreamvm_core_actor::AsyncPoll::Yield => TurnOutcome::YIELD,
                dreamvm_core_actor::AsyncPoll::WaitRecv => TurnOutcome::WAITING_RECV,
                dreamvm_core_actor::AsyncPoll::WaitTimerMs(ms) => {
                    let tok = timer_wheel.schedule(ms, pid.0);
                    TurnOutcome::waiting_timer(tok.0)
                }
                dreamvm_core_actor::AsyncPoll::Fault(code) => TurnOutcome::fault(code),
            }
        }
        #[allow(unreachable_patterns)]
        _ => TurnOutcome::fault(FAULT_EXIT),
    };

    drain_retired_requests(actor, events);
    if matches!(outcome.kind, TurnKind::WaitingRecv)
        && actor.hot.active_timer.is_some()
        && matches!(actor.exec.home, ExecutionHome::RustFuture(_))
    {
        outcome = TurnOutcome::waiting_timer(actor.hot.active_timer.0);
    }
    outcome
}

fn try_match_pending_call(
    heap: &mut dreamvm_core_heap::RegionOwner,
    active_calls: &mut Vec<ActivePendingCall>,
    msg: RawWord,
    events: &mut Vec<LocalTurnEvent>,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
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
                if (rs.get(ri)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                    return None;
                }
                let ref_id = rs.get(ri + 1)?.0;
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
                if (rs.get(ri)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                    return None;
                }
                let ref_id = rs.get(ri + 1)?.0;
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
                c.outbound_monitors.retain(|&(r, _)| r != call.mon_ref);
                c.flushed_monitors.insert(call.mon_ref);
            }
            events.push(LocalTurnEvent::Effect(ProcessEffect::Demonitor {
                target: call.target_pid,
                monitor_ref: call.mon_ref,
            }));
            true
        }
        Some(CallMatch::Down { call_idx, reason_w }) => {
            let call = active_calls.swap_remove(call_idx);
            let det = DetachedTerm::from_owner(heap, reason_w);
            let _ = call.cell.complete_down(det);
            if let Some(c) = cold.as_mut() {
                c.active_aliases.retain(|&r| r != call.alias_ref);
                c.outbound_monitors.retain(|&(r, _)| r != call.mon_ref);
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
                if (rs.get(ri)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                    return Some(false);
                }
                Some(rs.get(ri + 1)?.0 == alias_ref)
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

fn drain_retired_requests(actor: &mut Actor, events: &mut Vec<LocalTurnEvent>) {
    let retired_list = if let ExecutionHome::RustFuture(fh) = &mut actor.exec.home {
        let list: Vec<_> = fh
            .retired_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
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
        events.push(LocalTurnEvent::Effect(ProcessEffect::Demonitor {
            target: r.target_pid,
            monitor_ref: r.mon_ref,
        }));
    }
}

/// Pure-Rust multi-scheduler actor pool driving all 5 polyglot homes without
/// pulling BEAM bytecode or JIT dependencies.
pub struct NativeActorPool {
    /// Shared atom table.
    pub atoms: Arc<AtomTable>,
    /// Shared generational `PidSlotDirectory`.
    pub dir: Arc<PidSlotDirectory>,
    /// Shared process resource-owner registry.
    pub owners: Arc<CoreResourceOwnerRegistry>,
    shutdown: Arc<AtomicBool>,
    results: Arc<Mutex<HashMap<u64, NativeCompletedRecord>>>,
    workers: Vec<JoinHandle<()>>,
}

impl NativeActorPool {
    /// Starts `num_schedulers` OS worker threads driving `NativeShardState` loops.
    #[must_use]
    pub fn new(
        num_schedulers: usize,
        atoms: Arc<AtomTable>,
        owners: Arc<CoreResourceOwnerRegistry>,
        node_name: &str,
    ) -> Self {
        let atom_kill = atoms.intern("kill");
        let atom_killed = atoms.intern("killed");
        let atom_noproc = atoms.intern("noproc");
        let atom_local_node = atoms.intern(node_name);
        let dir = PidSlotDirectory::new(num_schedulers.max(1), atom_kill, atom_killed, atom_noproc);
        dir.set_local_node_atom(atom_local_node);
        let count = dir.num_schedulers();
        let shutdown = Arc::new(AtomicBool::new(false));
        let results = Arc::new(Mutex::new(HashMap::new()));
        let boot = Instant::now();

        let mut workers = Vec::with_capacity(count);
        for i in 0..count {
            let dir_c = Arc::clone(&dir);
            let atoms_c = Arc::clone(&atoms);
            let owners_c = Arc::clone(&owners);
            let shutdown_c = Arc::clone(&shutdown);
            let results_c = Arc::clone(&results);
            let handle = thread::Builder::new()
                .name(format!("dream-native-sched-{i}"))
                .spawn(move || {
                    let mut shard = NativeShardState::new(
                        i as u16,
                        Arc::clone(&dir_c),
                        atoms_c,
                        owners_c,
                        results_c,
                    );
                    while !shutdown_c.load(Ordering::Acquire) {
                        let now_ms = boot.elapsed().as_millis() as u64;
                        shard.advance_timers_to(now_ms);
                        if shard.step_one_turn() {
                            continue;
                        }
                        if shard.has_work() {
                            continue;
                        }
                        let wait_ms = shard
                            .timer_wheel
                            .earliest_active_deadline()
                            .map(|d| d.saturating_sub(now_ms).clamp(1, 5))
                            .unwrap_or(5);
                        dir_c.shards[i]
                            .doorbell
                            .park_timeout(Duration::from_millis(wait_ms));
                    }
                    shard.slots.clear();
                })
                .expect("spawn native scheduler thread");
            workers.push(handle);
        }

        Self {
            atoms,
            dir,
            owners,
            shutdown,
            results,
            workers,
        }
    }

    /// Spawns an `AsyncFutureHome` actor on the pool.
    pub fn spawn_async_future<F, Fut>(
        &self,
        name: Option<u32>,
        factory: F,
    ) -> Result<RawWord, SpawnRefusal>
    where
        F: FnOnce(AsyncHandle) -> Fut,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        // Registered before the body can run, as OTP's gen registers before init.
        if let Some(name) = name
            && !self.dir.register_name(name, pid)
        {
            self.dir.release_pid(pid);
            return Err(SpawnRefusal::NameTaken);
        }
        let fh = Box::new(AsyncFutureHome::new(pid, Arc::clone(&self.dir), factory));
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFuture(fh),
            initial_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
        });
        Ok(pid)
    }

    /// Spawns a `ServiceHomeObj` (`TypedGenServer` or custom service) on the pool.
    pub fn spawn_service_obj(&self, svc: Box<dyn ServiceHomeObj>) -> Result<RawWord, SpawnRefusal> {
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustService(svc),
            initial_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
        });
        Ok(pid)
    }

    /// Spawns a `TypedGenServer` service actor on the pool.
    pub fn spawn_service<S: TypedGenServer>(&self, state: S) -> Result<RawWord, SpawnRefusal> {
        self.spawn_service_obj(ServiceHome::boxed(state))
    }

    /// Spawns a scheduler-pinned `FiberCoroutine` actor on the pool.
    pub fn spawn_fiber<C: FiberCoroutine>(
        &self,
        name: Option<u32>,
        coro: C,
    ) -> Result<RawWord, SpawnRefusal> {
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        // Registered before the body can run, as OTP's gen registers before init.
        if let Some(name) = name
            && !self.dir.register_name(name, pid)
        {
            self.dir.release_pid(pid);
            return Err(SpawnRefusal::NameTaken);
        }
        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustFiber(Box::new(coro)),
            initial_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 128,
            mem_opts: SpawnMemOpts::default(),
        });
        Ok(pid)
    }

    /// Spawns a dedicated OS-thread actor (`ThreadHome`) bounded by `tier_pool`,
    /// running `finalizer` before `DrainThreadIdle` and releasing the pool permit
    /// strictly after `DrainThreadIdle` completes.
    pub fn spawn_thread<F, Fin>(
        &self,
        name: Option<u32>,
        tier_pool: &Arc<ThreadTierPool>,
        acquire_timeout: Duration,
        f: F,
        finalizer: Option<Fin>,
    ) -> Result<(RawWord, JoinHandle<()>, Arc<ThreadBridge>), SpawnRefusal>
    where
        F: FnOnce(&mut ThreadCtx) -> Result<DetachedTerm, DetachedTerm> + Send + 'static,
        Fin: FnOnce() + Send + 'static,
    {
        // OTP checks the process limit before any other spawn resource.
        let (sched_id, pid, slot_idx) = self
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(SpawnRefusal::ProcessLimit)?;
        // Registered before the body can run, as OTP's gen registers before init.
        if let Some(name) = name
            && !self.dir.register_name(name, pid)
        {
            self.dir.release_pid(pid);
            return Err(SpawnRefusal::NameTaken);
        }
        let Some(mut permit) = tier_pool.acquire_timeout(acquire_timeout) else {
            self.dir.release_pid(pid);
            return Err(SpawnRefusal::ThreadPoolExhausted);
        };
        let bridge = Arc::new(ThreadBridge::new());
        let dir_wake = Arc::clone(&self.dir);
        let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = dir_wake.send_signal(pid, SignalEnvelope::PollHome);
        });

        self.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustThread(Arc::clone(&bridge)),
            initial_link: None,
            initial_monitor: None,
            young_cap: 128,
            old_cap: 128,
            mem_opts: SpawnMemOpts::default(),
        });

        let bridge_thread = Arc::clone(&bridge);
        let dir_done = Arc::clone(&self.dir);
        let atoms = Arc::clone(&self.atoms);
        let join = thread::Builder::new()
            .name(format!("dream-native-thread-{}", pid.0))
            .spawn(move || {
                let mut tctx = ThreadCtx::new(pid, Arc::clone(&bridge_thread), wake_fn);
                let body_res = catch_unwind(AssertUnwindSafe(|| {
                    let _caught = CaughtDispatch::new();
                    f(&mut tctx)
                }))
                .unwrap_or_else(|payload| {
                    Err(rust_panic_exit_reason(
                        &mut tctx.local_heap,
                        &atoms,
                        &*payload,
                    ))
                });
                drop(tctx);
                if let Some(fin) = finalizer {
                    let _ = catch_unwind(AssertUnwindSafe(fin));
                }
                let final_eff = match body_res {
                    Ok(v) => ThreadOutboundEffect::FinishedOk(v),
                    Err(reason) => ThreadOutboundEffect::FinishedExit(reason),
                };
                bridge_thread.push_from_thread(final_eff);
                bridge_thread
                    .drain_idle_completed
                    .store(true, Ordering::Release);
                permit.release_on_drain_idle();
                let _ = dir_done.send_signal(pid, SignalEnvelope::PollHome);
            })
            .expect("spawn ThreadHome OS thread");

        Ok((pid, join, bridge))
    }

    /// Sends a `DetachedTerm` message or alias reply into the pool.
    pub fn send_external(&self, target: RawWord, payload: DetachedTerm) -> bool {
        self.dir.send_signal(
            target,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        )
    }

    /// Sends an alias reply (`ALIAS_REF_FLAG`) into the pool.
    pub fn send_alias_external(&self, alias_ref: u64, payload: DetachedTerm) -> bool {
        if (alias_ref & ALIAS_REF_FLAG) == 0 {
            return false;
        }
        self.dir
            .send_alias_reply(RawWord::nil(), alias_ref, payload)
    }

    /// Sends an external exit signal (`kill` sets the atomic `SLOT_KILLED` bit).
    pub fn exit_external(&self, target: RawWord, reason: DetachedTerm) -> bool {
        let direct_kill = reason.as_atom() == Some(self.dir.atom_kill);
        self.dir.send_signal(
            target,
            SignalEnvelope::Exit {
                from: RawWord::nil(),
                reason,
                linked: false,
                direct_kill,
            },
        )
    }

    /// Returns the recorded completion result for `pid` once it has exited.
    pub fn completed_record(&self, pid: RawWord) -> Option<NativeCompletedRecord> {
        self.results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&pid.0)
            .cloned()
    }

    /// Validates fiber scheduler pinning (`MigrationError::PinnedFiberSystemLimit`).
    pub const fn check_fiber_migration_allowed() -> Result<(), MigrationError> {
        Err(MigrationError::PinnedFiberSystemLimit)
    }

    /// Waits until `live_actors == 0` and all pending spawns have drained.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let live = self.dir.live_actors.load(Ordering::Acquire);
            let any_spawns = self.dir.shards.iter().any(|s| s.has_pending_spawns());
            if live == 0 && !any_spawns {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_micros(250));
        }
    }

    /// Stops all scheduler worker threads and joins them.
    pub fn shutdown_and_join(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.owners.stop_vm();
        for shard in &self.dir.shards {
            shard.doorbell.notify();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for NativeActorPool {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

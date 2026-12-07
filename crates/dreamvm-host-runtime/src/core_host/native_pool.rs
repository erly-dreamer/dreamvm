#![forbid(unsafe_code)]

//! Pure-Rust multi-scheduler actor pool built directly on `dreamvm-core-actor`
//! (`PidSlotDirectory`, `Actor`, `LocalTimerWheel`, `SignalEnvelope`, and
//! `OriginAlloc<Processes>`).
//!
//! Compiles in both `native-processes` (zero BEAM bytecode/JIT/code-server
//! dependencies) and `beam` builds, driving the polyglot Rust process homes
//! (`RustFuture`, including external `with_process` bodies, `RustService`,
//! `RustFiber`, and `RustThread`)
//! with deterministic `CoreResourceOwnerRegistry` owner-down sweeps.

use core::task::Poll;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dreamvm_core_actor::{
    ALIAS_REF_FLAG, Actor, ActorStatus, AsyncDriverCommand, BoundaryOutcome, CallDeadline,
    CallWaitSink, CaughtBeamException, ColdSuspendedState, DetachedTerm, ExecutionHome,
    ExpiredTimer, FiberCtx, FiberHome, FiberStep, HomeTag, LocalTimerWheel, OriginMonitor,
    PROC_FLAG_TRAP_EXIT, PendingSpawn, PidSlotDirectory, ProcessEffect, ServiceTurnStep,
    SignalEnvelope, SignalFoldResult, SpawnTarget, TIMER_KIND_ACTOR_RECV, TIMER_KIND_CALL_DEADLINE,
    TIMER_KIND_NATIVE_SLEEP, ThreadOutboundEffect, TimerToken, TurnKind, TurnOutcome,
    alloc_kernel_ref_id, cancel_all_call_waits, fold_signal_into_actor,
    prepare_call_wait_submission, retire_call_wait_timeout, retire_cancelled_call_wait_in_turn,
    rust_panic_exit_reason,
};
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_NORMAL, ATOM_OK, ATOM_TRUE, ATOM_UNDEF, AtomTable, RawWord,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwnerRegistry};
use dreamvm_resources::native_panic::CaughtDispatch;

const FAULT_EXIT: u32 = 1;

/// Completion record captured when an actor in [`NativeActorPool`] terminates.
#[derive(Clone, Debug)]
pub struct NativeCompletedRecord {
    /// Terminated actor immediate PID.
    pub pid: RawWord,
    /// Whether the actor completed its final turn (`true`) vs faulted or was
    /// terminated (`false`).
    pub normal: bool,
    /// The completed turn's return value, or the detached exit reason on a fault.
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
    expired_timers: Vec<ExpiredTimer>,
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
            .advance_tagged_to(now_ms, &mut self.expired_timers);
        let expired = core::mem::take(&mut self.expired_timers);
        for exp in &expired {
            let pid = exp.pid;
            let Some((sc, generation, slot_idx)) = pid.as_pid() else {
                continue;
            };
            if sc != self.sched_id {
                continue;
            }
            match exp.kind {
                TIMER_KIND_NATIVE_SLEEP => {
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                        && actor.hot.pid.as_pid().map(|(_, g, _)| g) == Some(generation)
                    {
                        let mut matched_act_id = None;
                        match &mut actor.exec.home {
                            ExecutionHome::RustFuture(fh)
                                if fh.sleep_timer.is_some()
                                    && fh.sleep_timer == exp.token
                                    && fh.sleep_seq == exp.aux =>
                            {
                                fh.notify_timer_fired();
                                matched_act_id = Some(fh.activation_id);
                            }
                            ExecutionHome::RustFiber(fib)
                                if fib.sleep_timer.is_some()
                                    && fib.sleep_timer == exp.token
                                    && fib.sleep_seq == exp.aux =>
                            {
                                fib.sleep_timer = TimerToken::NONE;
                                fib.sleep_seq = 0;
                                fib.sleep_fired = true;
                                matched_act_id = Some(fib.activation_id);
                            }
                            _ => {}
                        }
                        if matched_act_id.is_none()
                            && let Some(cold) = actor.exec.cold_suspended.as_deref_mut()
                        {
                            for act in &mut cold.caller_frames {
                                #[allow(irrefutable_let_patterns)]
                                if let dreamvm_core_actor::ParkedActivation::Native(n) = act {
                                    match &mut n.native {
                                        ExecutionHome::RustFuture(fh)
                                            if fh.sleep_timer.is_some()
                                                && fh.sleep_timer == exp.token
                                                && fh.sleep_seq == exp.aux =>
                                        {
                                            fh.notify_timer_fired();
                                            matched_act_id = Some(fh.activation_id);
                                            break;
                                        }
                                        ExecutionHome::RustFiber(fib)
                                            if fib.sleep_timer.is_some()
                                                && fib.sleep_timer == exp.token
                                                && fib.sleep_seq == exp.aux =>
                                        {
                                            fib.sleep_timer = TimerToken::NONE;
                                            fib.sleep_seq = 0;
                                            fib.sleep_fired = true;
                                            matched_act_id = Some(fib.activation_id);
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if let Some(act_id) = matched_act_id {
                            let _ = actor.wake_activation(act_id, &mut self.timer_wheel);
                        }
                    }
                }
                TIMER_KIND_CALL_DEADLINE => {
                    // OTP tie-break: drain queued signals first so an already-sent reply or DOWN
                    // wins over the expiring deadline.
                    self.drain_signals_for_slot(slot_idx as usize);
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                        && actor.hot.pid.as_pid().map(|(_, g, _)| g) == Some(generation)
                    {
                        let _ = retire_call_wait_timeout(
                            actor,
                            exp.aux,
                            &self.dir,
                            &mut self.timer_wheel,
                        );
                    }
                }
                _ => {
                    let _ = TIMER_KIND_ACTOR_RECV;
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
                        && actor.hot.pid.as_pid().map(|(_, g, _)| g) == Some(generation)
                    {
                        actor.hot.active_timer = TimerToken::NONE;
                        actor.wake_from_park();
                    }
                }
            }
        }
        let mut reuse = expired;
        reuse.clear();
        self.expired_timers = reuse;
    }

    fn drain_signals_for_slot(&mut self, slot_idx: usize) {
        let Some(actor_pid) = self
            .slots
            .get(slot_idx)
            .and_then(|s| s.as_ref().map(|a| a.hot.pid))
        else {
            return;
        };
        let Some(ps) = self
            .dir
            .shards
            .get(self.sched_id as usize)
            .and_then(|sh| sh.slot_arc(slot_idx as u32))
        else {
            return;
        };
        self.drained_signals.clear();
        ps.drain_into(&mut self.drained_signals);
        let killed_flag = ps.is_killed();
        if self.drained_signals.is_empty() && !killed_flag {
            let qlen = self
                .slots
                .get(slot_idx)
                .and_then(Option::as_ref)
                .map_or(0, |a| a.exec.mailbox.unread_len(a.hot.msg_head) as u32);
            ps.finish_folding_signals(qlen);
            return;
        }
        let mut signals =
            core::mem::replace(&mut self.drained_signals, Vec::new_in(OriginAlloc::new()));
        signals.reverse();
        let mut term_reason: Option<DetachedTerm> = None;
        let mut unfolded: Vec<SignalEnvelope, OriginAlloc<Processes>> =
            Vec::new_in(OriginAlloc::new());
        while let Some(sig) = signals.pop() {
            if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                match sig {
                    SignalEnvelope::PollHome => {
                        actor.wake_from_park();
                        continue;
                    }
                    SignalEnvelope::WakeActivation { activation_id } => {
                        let _ = actor.wake_activation(activation_id, &mut self.timer_wheel);
                        continue;
                    }
                    other => {
                        match fold_signal_into_actor(actor, other, &self.dir, &mut self.timer_wheel)
                        {
                            SignalFoldResult::KeepRunning { woke } => {
                                if woke {
                                    actor.wake_from_park();
                                }
                            }
                            SignalFoldResult::Terminate { reason } => {
                                term_reason = Some(reason);
                                break;
                            }
                        }
                    }
                }
            }
        }
        // Signals queued behind the one that ended the process are answered
        // as signals to an exited process (`erts_proc_sig_handle_exit`).
        if term_reason.is_some() {
            while let Some(sig) = signals.pop() {
                unfolded.push(sig);
            }
        }
        signals.clear();
        if self.drained_signals.capacity() < signals.capacity() {
            self.drained_signals = signals;
        }
        if term_reason.is_none() && killed_flag {
            term_reason = Some(DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed)));
        }
        if let Some(reason) = term_reason {
            ps.finish_folding_signals(0);
            self.terminate_slot_with_unfolded(slot_idx, actor_pid, false, reason, unfolded);
        } else {
            let qlen = self
                .slots
                .get(slot_idx)
                .and_then(Option::as_ref)
                .map_or(0, |a| a.exec.mailbox.unread_len(a.hot.msg_head) as u32);
            ps.finish_folding_signals(qlen);
        }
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
            self.drain_signals_for_slot(slot_idx);
        }
    }

    fn install_pending_spawn(&mut self, req: PendingSpawn) {
        if !self.dir.is_alive(req.pid) {
            return;
        }
        self.ensure_slot(req.slot_idx);
        let mut actor = match req.target {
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
                ExecutionHome::RustFiber(Box::new(FiberHome::new(coro))),
                req.young_cap,
                req.old_cap,
            ),
            SpawnTarget::RustThread(th) => Actor::new_with_home(
                req.pid,
                HomeTag::RustThread,
                ExecutionHome::RustThread(th),
                req.young_cap,
                req.old_cap,
            ),
            #[allow(unreachable_patterns)]
            _ => {
                self.dir.release_pid(req.pid);
                return;
            }
        };
        if let Some(leader) = &req.group_leader {
            actor.set_group_leader(leader);
        }
        for (key, value) in &req.dictionary {
            dreamvm_core_actor::exchange_pdict_entry(
                &mut actor.exec.cold_suspended,
                &mut actor.exec.heap,
                *key,
                Some(value.clone()),
            );
        }
        actor.hot.trap_exit = req.mem_opts.trap_exit;
        if req.mem_opts.trap_exit
            && let Some(published) = self
                .dir
                .shards
                .get(self.sched_id as usize)
                .and_then(|sh| sh.slot_arc(req.slot_idx))
        {
            published
                .proc_flags_bits
                .fetch_or(PROC_FLAG_TRAP_EXIT, Ordering::Release);
        }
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
        // A remote monitor is recorded under `nil` and its transport already
        // went out through distribution, so there is no local signal to send
        // (nor a local `noproc` DOWN to fabricate for it).
        if let ProcessEffect::Monitor { target, .. } | ProcessEffect::Demonitor { target, .. } =
            effect
            && target == RawWord::NIL
        {
            return;
        }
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
                            seq_token: None,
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
                        seq_token: None,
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
            let origin_slot = self
                .dir
                .slot_for_pid(pid)
                .map_or(0, |s| s.native_origin_slot());
            let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            let out = poll_native_home_turn(
                actor,
                &self.dir,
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
                        .fetch_or(PROC_FLAG_TRAP_EXIT, Ordering::Release);
                } else {
                    published
                        .proc_flags_bits
                        .fetch_and(!PROC_FLAG_TRAP_EXIT, Ordering::Release);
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
            TurnKind::Yield | TurnKind::Trap | TurnKind::EnterNative => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    actor.hot.status = ActorStatus::Runnable;
                }
            }
            TurnKind::WaitingRecv => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    let wake_pending = actor
                        .exec
                        .cold_suspended
                        .as_mut()
                        .is_some_and(|c| core::mem::replace(&mut c.active_wake_pending, false));
                    let heap_ref = &actor.exec.heap;
                    let has_matching = match &actor.exec.home {
                        ExecutionHome::RustService(svc) => actor
                            .exec
                            .mailbox
                            .has_matching(actor.hot.msg_head, |w| svc.accepts_message(heap_ref, w)),
                        ExecutionHome::RustFuture(fh) => fh.active_recv_demand().is_some_and(|f| {
                            actor
                                .exec
                                .mailbox
                                .has_matching(actor.hot.msg_head, |w| f.matches(heap_ref, w))
                        }),
                        _ => actor.exec.mailbox.has_unread(actor.hot.msg_head),
                    };
                    if wake_pending || has_matching {
                        actor.hot.status = ActorStatus::Runnable;
                    } else {
                        actor.hot.status = ActorStatus::WaitingRecv;
                    }
                }
            }
            TurnKind::WaitingNative => {
                if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                    let wake_pending = actor
                        .exec
                        .cold_suspended
                        .as_mut()
                        .is_some_and(|c| core::mem::replace(&mut c.active_wake_pending, false));
                    if wake_pending {
                        actor.hot.status = ActorStatus::Runnable;
                    } else {
                        actor.hot.status = ActorStatus::WaitingNative;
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
        if let Some(Some(actor)) = self.slots.get(slot_idx)
            && let Some(ps) = self
                .dir
                .shards
                .get(self.sched_id as usize)
                .and_then(|sh| sh.slot_arc(slot_idx as u32))
        {
            let qlen = actor.exec.mailbox.unread_len(actor.hot.msg_head) as u32;
            if ps.msg_queue_len.load(Ordering::Relaxed) != qlen {
                ps.msg_queue_len.store(qlen, Ordering::Release);
            }
        }
        true
    }

    /// Retires the processes still resident when the pool stops: a thread
    /// home's host thread learns its process is gone, and each pid leaves the
    /// directory, so nothing can deliver to it any more.
    fn retire_residents(&mut self) {
        for mut actor in self.slots.drain(..).flatten() {
            let pid = actor.hot.pid;
            cancel_all_call_waits(&mut actor, &self.dir, &mut self.timer_wheel);
            match &mut actor.exec.home {
                ExecutionHome::RustFuture(fh) => fh.cancel_sleep_timer(&mut self.timer_wheel),
                ExecutionHome::RustFiber(fib) => fib.cancel_sleep_timer(&mut self.timer_wheel),
                ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
                _ => {}
            }
            if let Some(cold) = actor.exec.cold_suspended.as_deref_mut() {
                for act in &mut cold.caller_frames {
                    #[allow(irrefutable_let_patterns)]
                    if let dreamvm_core_actor::ParkedActivation::Native(n) = act {
                        match &mut n.native {
                            ExecutionHome::RustFuture(fh) => {
                                fh.cancel_sleep_timer(&mut self.timer_wheel);
                            }
                            ExecutionHome::RustFiber(fib) => {
                                fib.cancel_sleep_timer(&mut self.timer_wheel);
                            }
                            ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
                            _ => {}
                        }
                    }
                }
            }
            if let Some(core_pid) = dreamvm_resources::core_resource::CorePid::from_raw(pid) {
                let _ = self
                    .owners
                    .fire_owner_down_with_reason(core_pid, Some("shutdown"));
            }
            drop_actor_contained(actor);
            self.dir.release_pid(pid);
        }
    }

    fn terminate_slot(
        &mut self,
        slot_idx: usize,
        actor_pid: RawWord,
        normal: bool,
        value_or_reason: DetachedTerm,
    ) {
        self.terminate_slot_with_unfolded(
            slot_idx,
            actor_pid,
            normal,
            value_or_reason,
            Vec::new_in(OriginAlloc::new()),
        );
    }

    fn terminate_slot_with_unfolded(
        &mut self,
        slot_idx: usize,
        actor_pid: RawWord,
        normal: bool,
        value_or_reason: DetachedTerm,
        unfolded: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    ) {
        let Some(mut actor) = self.slots.get_mut(slot_idx).and_then(Option::take) else {
            self.dir.release_pid(actor_pid);
            if !unfolded.is_empty() {
                self.dir.answer_signals_after_exit(actor_pid, unfolded);
            }
            return;
        };
        // As a BEAM process does, end liveness and cancel the timers addressed
        // to this process before any link or monitor hears of the exit, so an
        // observer that saw the `DOWN` finds the process dead and its timers
        // gone (OTP's `erts_cancel_bif_timers` runs before exit signals go out).
        // Signals queued after the last drain are answered below, once the
        // installed links and monitors have been told.
        let queued = self.dir.begin_exit(actor_pid);
        if actor.hot.active_timer.is_some() {
            let _ = self.timer_wheel.cancel(actor.hot.active_timer);
            actor.hot.active_timer = TimerToken::NONE;
        }
        cancel_all_call_waits(&mut actor, &self.dir, &mut self.timer_wheel);
        match &mut actor.exec.home {
            ExecutionHome::RustFuture(fh) => fh.cancel_sleep_timer(&mut self.timer_wheel),
            ExecutionHome::RustFiber(fib) => fib.cancel_sleep_timer(&mut self.timer_wheel),
            ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
            _ => {}
        }
        if let Some(cold) = actor.exec.cold_suspended.as_deref_mut() {
            for act in &mut cold.caller_frames {
                #[allow(irrefutable_let_patterns)]
                if let dreamvm_core_actor::ParkedActivation::Native(n) = act {
                    match &mut n.native {
                        ExecutionHome::RustFuture(fh) => {
                            fh.cancel_sleep_timer(&mut self.timer_wheel);
                        }
                        ExecutionHome::RustFiber(fib) => {
                            fib.cancel_sleep_timer(&mut self.timer_wheel);
                        }
                        ExecutionHome::RustThread(th) => th.bridge.notify_actor_terminated(),
                        _ => {}
                    }
                }
            }
        }
        if let Some(core_pid) = CorePid::from_raw(actor_pid) {
            let reason_str = if normal {
                "normal".to_owned()
            } else {
                value_or_reason
                    .as_atom()
                    .and_then(|a| self.atoms.resolve(a))
                    .unwrap_or_else(|| format!("{value_or_reason:?}"))
            };
            let _ = self
                .owners
                .fire_owner_down_with_reason(core_pid, Some(&reason_str));
        }

        // The name is free before linked processes see the exit.
        self.dir.unregister_pid(actor_pid);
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

        for OriginMonitor {
            monitor_ref: mon_ref,
            target: target_pid,
            ..
        } in outbound_monitors
        {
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
                    seq_token: None,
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
        if !unfolded.is_empty() {
            self.dir.answer_signals_after_exit(actor_pid, unfolded);
        }
        if let Some(queued) = queued {
            self.dir.answer_signals_after_exit(actor_pid, queued);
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

        drop_actor_contained(actor);
        self.dir.release_pid(actor_pid);
    }
}

/// Drops a retired actor. A panic in a destructor it owns (a future's or a
/// callback's captures) is contained, so the pid is still released and the
/// scheduler thread keeps running.
fn drop_actor_contained(actor: Actor) {
    let _caught = CaughtDispatch::new();
    if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(actor))) {
        dispose_panic_payload(payload);
    }
}

/// Drops a caught panic payload, forgetting a second payload its own drop
/// raises. Call it while a `CaughtDispatch` guard is held, so a panic in the
/// drop is reported as contained too.
fn dispose_panic_payload(payload: Box<dyn core::any::Any + Send>) {
    if let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
        core::mem::forget(nested);
    }
}

/// Drives one turn of a Rust home. A panic in its callbacks exits only this
/// process with `{rust_panic, Message}`; the scheduler thread keeps running.
fn poll_native_home_turn(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<LocalTurnEvent>,
    self_term_out: &mut Option<DetachedTerm>,
) -> TurnOutcome {
    // The guard also spans the payload's disposal: dropping the payload can
    // panic too, and that panic is contained the same way.
    let _caught = CaughtDispatch::new();
    let turn = catch_unwind(AssertUnwindSafe(|| {
        drive_home_turn(actor, dir, atoms, timer_wheel, events, self_term_out)
    }));
    turn.unwrap_or_else(|payload| {
        *self_term_out = Some(rust_panic_exit_reason(
            &mut actor.exec.heap,
            atoms,
            &*payload,
        ));
        dispose_panic_payload(payload);
        TurnOutcome::fault(FAULT_EXIT)
    })
}

fn drive_home_turn(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<LocalTurnEvent>,
    self_term_out: &mut Option<DetachedTerm>,
) -> TurnOutcome {
    let pid = actor.hot.pid;
    let atom_gen_call = atoms.intern("$gen_call");
    let atom_gen_cast = atoms.intern("$gen_cast");
    let atom_alias = atoms.intern("alias");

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

    let mut pending_start_calls: Vec<PendingStartCall> = Vec::new();

    let outcome = match &mut actor.exec.home {
        ExecutionHome::RustFuture(fh) => {
            let act_id = fh.activation_id;
            let mut popped_traces = Vec::new();
            let poll_res = if fh.is_external() {
                let res = fh.poll_future();
                fh.satisfy_external_recv_demands(
                    &mut actor.exec.mailbox,
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    &mut actor.exec.heap,
                    &mut popped_traces,
                );
                res
            } else {
                fh.poll_future_with_mailbox(
                    &mut actor.exec.mailbox,
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    &mut actor.exec.heap,
                    &mut popped_traces,
                )
            };

            let cmds = fh.drain_commands();
            let mut pdict_answered = false;
            let mut apply_answered = false;
            for cmd in cmds {
                match cmd {
                    AsyncDriverCommand::Send { to, payload } => {
                        let target = crate::core_host::homes::local_pid(to);
                        events.push(LocalTurnEvent::Send { target, payload });
                    }
                    AsyncDriverCommand::AliasSend { alias_ref, payload } => {
                        events.push(LocalTurnEvent::AliasSend { alias_ref, payload });
                    }
                    AsyncDriverCommand::Effect(effect) => {
                        effect.record(&mut actor.exec.links, &mut actor.exec.cold_suspended);
                        events.push(LocalTurnEvent::Effect(effect));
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
                        if mod_name == "__dreamvm_host" {
                            if fun_name == "set_trap_exit"
                                && let Some(val_det) = args.first()
                            {
                                let prev = actor.hot.trap_exit;
                                let enabled = val_det.as_atom() == Some(ATOM_TRUE);
                                actor.hot.trap_exit = enabled;
                                let prev_w =
                                    RawWord::atom(if prev { ATOM_TRUE } else { ATOM_FALSE });
                                fh.deliver_apply_outcome(Ok(DetachedTerm::immediate(prev_w)));
                                apply_answered = true;
                                continue;
                            }
                            if fun_name == "raise_exit"
                                && let Some(reason_det) = args.first()
                            {
                                *self_term_out = Some(reason_det.clone());
                                return TurnOutcome::fault(FAULT_EXIT);
                            }
                        }
                        if catch_exceptions {
                            fh.deliver_apply_outcome(Err(CaughtBeamException {
                                class: RawWord::atom(ATOM_ERROR),
                                reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                                stacktrace: DetachedTerm::immediate(RawWord::nil()),
                            }));
                            apply_answered = true;
                        } else {
                            *self_term_out =
                                Some(DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)));
                            return TurnOutcome::fault(FAULT_EXIT);
                        }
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
            if fh.is_external() {
                fh.satisfy_external_recv_demands(
                    &mut actor.exec.mailbox,
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    &mut actor.exec.heap,
                    &mut popped_traces,
                );
            }
            // An external body polls on its caller's executor; it consumes the
            // messages and completions delivered in this turn.
            fh.wake_external();
            match poll_res {
                Poll::Ready(ret_val) => {
                    fh.cancel_sleep_timer(timer_wheel);
                    TurnOutcome::completed(ret_val)
                }
                Poll::Pending => {
                    let answered = pdict_answered || apply_answered || slept;
                    let heap_ref = &actor.exec.heap;
                    let demand = fh.active_recv_demand();
                    let has_matching = demand.is_some_and(|f| {
                        actor
                            .exec
                            .mailbox
                            .has_matching(actor.hot.msg_head, |w| f.matches(heap_ref, w))
                    });
                    if fh.has_pending_apply() || ((answered || has_matching) && !fh.is_external()) {
                        TurnOutcome::YIELD
                    } else if demand.is_some() {
                        TurnOutcome::WAITING_RECV
                    } else {
                        TurnOutcome::WAITING_NATIVE
                    }
                }
            }
        }
        ExecutionHome::RustService(svc) => {
            let pending = actor
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|cold| cold.pending_service_step.take());
            let mut outbound = Vec::new();
            let mut alias_outbound = Vec::new();
            let step = if let Some(step) = pending {
                step
            } else if let Some(step) = svc.step_pending(
                pid,
                &mut actor.exec.heap,
                &mut outbound,
                &mut alias_outbound,
            ) {
                step
            } else {
                let heap_ref = &actor.exec.heap;
                let Some((msg, _ctok)) = actor.exec.mailbox.pop_matching_with_causal(
                    &mut actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    |w| svc.accepts_message(heap_ref, w),
                ) else {
                    return TurnOutcome::WAITING_RECV;
                };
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
            // This pool runs no BEAM code: a caught apply resumes the service
            // with `error:undef`, and the step it returns runs next turn, so a
            // chain of applies shares the scheduler with other processes.
            let step = match step {
                ServiceTurnStep::ApplyBeam {
                    catch_exceptions: true,
                    ..
                } => {
                    let next = svc.resume_after_apply(
                        pid,
                        BoundaryOutcome::Caught {
                            class: RawWord::atom(ATOM_ERROR),
                            reason: RawWord::atom(ATOM_UNDEF),
                            stacktrace: RawWord::nil(),
                        },
                        &mut actor.exec.heap,
                        &mut outbound,
                        &mut alias_outbound,
                    );
                    actor
                        .exec
                        .cold_suspended
                        .get_or_insert_with(ColdSuspendedState::new_empty)
                        .pending_service_step = Some(next);
                    None
                }
                other => Some(other),
            };
            dreamvm_core_actor::flush_monitors(
                &mut actor.exec.cold_suspended,
                svc.take_flushed_monitors(),
            );
            // A native VM traces nothing, so the sends' names are dropped.
            let _ = svc.take_send_names();
            for (target, payload) in outbound {
                events.push(LocalTurnEvent::Send { target, payload });
            }
            for (alias_ref, payload) in alias_outbound {
                events.push(LocalTurnEvent::AliasSend { alias_ref, payload });
            }
            match step {
                None => TurnOutcome::YIELD,
                Some(ServiceTurnStep::WaitForMessage) => TurnOutcome::WAITING_RECV,
                Some(ServiceTurnStep::YieldMore) => {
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
                Some(ServiceTurnStep::ApplyBeam { .. }) => {
                    *self_term_out = Some(DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)));
                    TurnOutcome::fault(FAULT_EXIT)
                }
                // A native VM has no logger to report to.
                Some(
                    ServiceTurnStep::Stop { reason } | ServiceTurnStep::StopReported { reason, .. },
                ) => {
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
                        traced_sends: None,
                    };
                    fib.coro.resume(&mut fctx)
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
                                TIMER_KIND_NATIVE_SLEEP,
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
                        let mon_ref = alloc_kernel_ref_id();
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
                        // This pool runs no BEAM code, so it answers the apply
                        // itself; the fiber takes the answer on its next turn.
                        let host_call = mod_name == "__dreamvm_host";
                        let answer = match (fun_name.as_str(), args.first()) {
                            ("set_trap_exit", Some(&enabled)) if host_call => {
                                let prev = actor.hot.trap_exit;
                                actor.hot.trap_exit = enabled == RawWord::atom(ATOM_TRUE);
                                BoundaryOutcome::Returned(RawWord::atom(if prev {
                                    ATOM_TRUE
                                } else {
                                    ATOM_FALSE
                                }))
                            }
                            ("raise_exit", Some(&reason_w)) if host_call => {
                                *self_term_out =
                                    Some(DetachedTerm::from_owner(&mut actor.exec.heap, reason_w));
                                return TurnOutcome::fault(FAULT_EXIT);
                            }
                            _ if catch_exceptions => BoundaryOutcome::Caught {
                                class: RawWord::atom(ATOM_ERROR),
                                reason: RawWord::atom(ATOM_UNDEF),
                                stacktrace: RawWord::nil(),
                            },
                            _ => {
                                *self_term_out =
                                    Some(DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)));
                                return TurnOutcome::fault(FAULT_EXIT);
                            }
                        };
                        fib.pending_resume = Some(answer);
                        TurnOutcome::YIELD
                    }
                    FiberStep::Done(val) => {
                        fib.cancel_sleep_timer(timer_wheel);
                        TurnOutcome::completed(val)
                    }
                }
            }
        }
        ExecutionHome::RustThread(th) => {
            let act_id = th.bridge.activation_id;
            let mut popped_traces = Vec::new();
            let mut has_recv_demand = th.bridge.satisfy_mailbox_demands(
                &mut actor.exec.mailbox,
                &mut actor.hot.msg_head,
                &mut actor.hot.save_cursor,
                &mut actor.exec.heap,
                &mut popped_traces,
            );
            for eff in th.bridge.drain_from_thread() {
                match eff {
                    ThreadOutboundEffect::Send { to, payload } => {
                        let target = crate::core_host::homes::local_pid(to);
                        events.push(LocalTurnEvent::Send { target, payload });
                    }
                    ThreadOutboundEffect::AliasSend { alias_ref, payload } => {
                        events.push(LocalTurnEvent::AliasSend { alias_ref, payload });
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
                        effect.record(&mut actor.exec.links, &mut actor.exec.cold_suspended);
                        if let Some(mon_ref) = demonitor_ref {
                            th.bridge.finish_demonitor(mon_ref, had_outbound);
                        }
                        events.push(LocalTurnEvent::Effect(effect));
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
                        let mon_ref = alloc_kernel_ref_id();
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
                    ThreadOutboundEffect::ApplyBeam { .. } => {
                        th.bridge.push_apply_outcome(Err(CaughtBeamException {
                            class: RawWord::atom(ATOM_ERROR),
                            reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                            stacktrace: DetachedTerm::immediate(RawWord::nil()),
                        }));
                    }
                    ThreadOutboundEffect::FinishedOk(ret_det) => {
                        let ret_w = ret_det.materialize_into(&mut actor.exec.heap);
                        return TurnOutcome::completed(ret_w);
                    }
                    ThreadOutboundEffect::FinishedOutcome(_) => {
                        return TurnOutcome::completed(RawWord::atom(ATOM_OK));
                    }
                    ThreadOutboundEffect::FinishedExit(reason_det) => {
                        *self_term_out = Some(reason_det);
                        return TurnOutcome::fault(FAULT_EXIT);
                    }
                }
            }
            has_recv_demand |= th.bridge.satisfy_mailbox_demands(
                &mut actor.exec.mailbox,
                &mut actor.hot.msg_head,
                &mut actor.hot.save_cursor,
                &mut actor.exec.heap,
                &mut popped_traces,
            );
            if has_recv_demand {
                TurnOutcome::WAITING_RECV
            } else {
                TurnOutcome::WAITING_NATIVE
            }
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

    for call in pending_start_calls {
        let PendingStartCall {
            act_id,
            alias_ref,
            mon_ref,
            target,
            req_payload,
            deadline,
            sink,
        } = call;
        let Ok(env_det) = prepare_call_wait_submission(
            actor,
            timer_wheel,
            atom_gen_call,
            atom_alias,
            act_id,
            alias_ref,
            mon_ref,
            target,
            req_payload,
            deadline,
            sink,
        ) else {
            continue;
        };
        events.push(LocalTurnEvent::Effect(ProcessEffect::Monitor {
            target,
            monitor_ref: mon_ref,
        }));
        events.push(LocalTurnEvent::Send {
            target,
            payload: env_det,
        });
    }

    drain_retired_requests(actor, dir, timer_wheel, events);
    actor.reclaim_cold_if_quiescent();
    outcome
}

fn drain_retired_requests(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    timer_wheel: &mut LocalTimerWheel,
    events: &mut Vec<LocalTurnEvent>,
) {
    let retired_list = if let ExecutionHome::RustFuture(fh) = &mut actor.exec.home {
        fh.retired_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect()
    } else {
        Vec::new()
    };
    for r in retired_list {
        if let Some((target, monitor_ref)) =
            retire_cancelled_call_wait_in_turn(actor, r, dir, timer_wheel)
        {
            events.push(LocalTurnEvent::Effect(ProcessEffect::Demonitor {
                target,
                monitor_ref,
            }));
        }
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

        // The pool owns each worker as soon as it starts, so a failed start
        // unwinds through `Drop`, which stops and joins those already running.
        let mut pool = Self {
            atoms,
            dir,
            owners,
            shutdown,
            results,
            workers: Vec::with_capacity(count),
        };
        for i in 0..count {
            let _ = pool.dir.shards[i].mark_worker_started();
            let dir_c = Arc::clone(&pool.dir);
            let atoms_c = Arc::clone(&pool.atoms);
            let owners_c = Arc::clone(&pool.owners);
            let shutdown_c = Arc::clone(&pool.shutdown);
            let results_c = Arc::clone(&pool.results);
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
                    shard.timer_wheel.set_origin(boot);
                    while !shutdown_c.load(Ordering::Acquire) {
                        let now_ms =
                            u64::try_from(shard.timer_wheel.now().as_millis()).unwrap_or(u64::MAX);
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
                            .map(|d| d.saturating_sub(now_ms).min(5))
                            .unwrap_or(5);
                        if wait_ms == 0 {
                            continue;
                        }
                        dir_c.shards[i].park(
                            Duration::from_millis(wait_ms),
                            dir_c.statistics.msacc_enabled(),
                        );
                    }
                    shard.retire_residents();
                })
                .expect("spawn native scheduler thread");
            pool.workers.push(handle);
        }
        pool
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
                seq_token: None,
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

    /// Waits until `live_actors == 0` and all pending spawns have drained.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let live = self.dir.live_actors.load(Ordering::Acquire);
            let any_spawns = self.dir.shards.iter().any(|s| s.has_pending_spawns());
            if live == 0 && !any_spawns {
                return true;
            }
            if deadline.is_some_and(|dl| Instant::now() >= dl) {
                return false;
            }
            thread::sleep(Duration::from_micros(250));
        }
    }

    /// Stops all scheduler worker threads and joins every one of them,
    /// returning the panic payloads of the workers that panicked.
    pub fn shutdown_and_join(&mut self) -> Vec<Box<dyn core::any::Any + Send>> {
        self.shutdown.store(true, Ordering::Release);
        self.owners.stop_vm();
        for shard in &self.dir.shards {
            shard.doorbell.notify();
        }
        self.workers
            .drain(..)
            .filter_map(|handle| handle.join().err())
            .collect()
    }
}

impl Drop for NativeActorPool {
    fn drop(&mut self) {
        let _caught = CaughtDispatch::new();
        for payload in self.shutdown_and_join() {
            dispose_panic_payload(payload);
        }
    }
}

#[cfg(all(test, feature = "fiber", feature = "tokio"))]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use dreamvm_core_actor::{BoundaryOutcome, GenCallFrom, SignalEnvelope, SuspendSignal};
    use dreamvm_nif::core_codec::OwnedTerm;

    use crate::core_host::{CoreCallReply, CoreDeferredReply, CoreServiceCtx, CoreTypedService};
    use crate::{Delivery, ProcessHandle, ProcessSpec, Vm, VmConfig, atom};

    const TIMEOUT: Duration = Duration::from_secs(5);

    /// Sends `step` from `suspender` to `target`, as `suspend_process/1`
    /// and `resume_process/1` do.
    fn suspend_step(vm: &Vm, target: &ProcessHandle, step: SuspendSignal) {
        let dir = &vm.node().core().inner.dir;
        assert!(dir.send_signal(target.raw_pid(), SignalEnvelope::Suspend(step)));
    }

    /// A suspended thread, stackful fiber or async process holds the mail sent
    /// while it is suspended, and receives it once resumed.
    #[test]
    fn a_suspended_native_process_stays_held_until_resumed() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM");
        let node = vm.node();
        let suspender = node
            .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
                ctx.ready();
                let _ = ctx.recv::<OwnedTerm>();
                Ok(())
            }))
            .expect("suspender");
        let (tx, rx) = mpsc::channel();
        let thread_tx = tx.clone();
        let thread = node
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                while let Some(Delivery::Info(msg)) = ctx.recv::<OwnedTerm>() {
                    let _ = thread_tx.send(("thread", msg.as_atom()));
                }
                Ok(())
            }))
            .expect("thread home");
        let fiber_tx = tx.clone();
        let fiber = node
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                loop {
                    if let Delivery::Info(msg) = fiber.recv::<OwnedTerm>() {
                        let _ = fiber_tx.send(("fiber", msg.as_atom()));
                    }
                }
            }))
            .expect("fiber home");
        let async_home = node
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                while let Some(Delivery::Info(msg)) = ctx.recv::<OwnedTerm>().await {
                    let _ = tx.send(("async", msg.as_atom()));
                }
                Ok(())
            }))
            .expect("async home");

        let by = suspender.raw_pid();
        for home in [&thread, &fiber, &async_home] {
            suspend_step(&vm, home, SuspendSignal::Monitor { suspender: by });
            home.send_blocking(atom("held")).expect("send");
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "no suspended home runs"
        );
        for home in [&thread, &fiber, &async_home] {
            suspend_step(&vm, home, SuspendSignal::Demonitor { suspender: by });
        }
        let mut released: Vec<_> = (0..3)
            .map(|_| rx.recv_timeout(TIMEOUT).expect("released"))
            .collect();
        released.sort_by_key(|(home, _)| *home);
        assert_eq!(
            released,
            [
                ("async", Some(atom("held"))),
                ("fiber", Some(atom("held"))),
                ("thread", Some(atom("held"))),
            ]
        );
    }

    /// An async process gets the answer to a host call this pool resolves
    /// itself without waiting for unrelated mail.
    #[test]
    fn a_native_async_apply_answer_resumes_the_process() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM");
        let (tx, rx) = mpsc::channel();
        let _process = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |ctx| async move {
                let answer = ctx
                    .apply_caught::<i64, OwnedTerm>("__dreamvm_host", "no_such_host_call", &[])
                    .await;
                let _ = tx.send(answer.is_err());
                Ok(())
            }))
            .expect("async home");
        assert_eq!(rx.recv_timeout(TIMEOUT), Ok(true), "caught undef arrives");
    }

    /// A fiber whose acknowledged `trap_exit` change is followed by another
    /// host call has that call answered too.
    #[test]
    fn a_native_fiber_apply_after_a_trap_exit_ack_is_answered() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM");
        let (tx, rx) = mpsc::channel();
        let _process = vm
            .node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                fiber.trap_exit(true);
                fiber.trap_exit(false);
                let caught = fiber
                    .apply_caught::<i64, OwnedTerm>("__dreamvm_host", "no_such_host_call", &[])
                    .is_err();
                let _ = tx.send(caught);
                Ok(())
            }))
            .expect("fiber home");
        assert_eq!(
            rx.recv_timeout(TIMEOUT),
            Ok(true),
            "the fiber runs to its end"
        );
    }

    struct CaughtApplyService {
        pending: Option<CoreDeferredReply>,
    }

    impl CoreTypedService for CaughtApplyService {
        type CallReq = i64;
        type CallReply = bool;
        type CastMsg = ();

        fn handle_call(
            &mut self,
            from: GenCallFrom,
            _req: i64,
            ctx: &mut CoreServiceCtx<'_>,
        ) -> CoreCallReply<bool> {
            self.pending = Some(ctx.defer(from));
            ctx.request_apply_beam::<i64>("absent_module", "absent_function", &[], true)
                .expect("schedule apply");
            CoreCallReply::Defer
        }

        fn on_apply_complete(&mut self, outcome: BoundaryOutcome, ctx: &mut CoreServiceCtx<'_>) {
            if let Some(waiter) = self.pending.take() {
                let caught = matches!(outcome, BoundaryOutcome::Caught { .. });
                let _ = ctx.reply_deferred(waiter, &caught);
            }
        }
    }

    /// A typed service's caught apply reaches its continuation, which can
    /// still answer the deferred call.
    #[test]
    fn a_native_service_caught_apply_reaches_its_continuation() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("Rust-only VM");
        let service = vm
            .node()
            .core()
            .spawn_service(CaughtApplyService { pending: None }, None)
            .expect("service");
        let caught: bool = service
            .call_blocking(&1_i64, TIMEOUT)
            .expect("deferred reply");
        assert!(caught);
        let _ = service.exit("kill");
    }

    /// Stopping the pool retires the processes still resident in it, even
    /// past one whose captured state panics as it drops: a thread home waiting
    /// for mail is released at once, and the directory no longer delivers to
    /// either pid.
    #[test]
    fn a_stopped_pool_retires_its_resident_processes() {
        use crate::core_host::{CoreProcessSpec, CoreVm, CoreVmConfig};

        struct PanicsOnDrop;
        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                panic!("captured state dropped");
            }
        }

        let vm = CoreVm::start_native(
            CoreVmConfig::new()
                .schedulers(1)
                .drain_timeout(Duration::from_millis(50)),
        )
        .expect("native core VM");
        let dir = std::sync::Arc::clone(&vm.node().inner.dir);
        let (tx, rx) = mpsc::channel();
        let parked_tx = tx.clone();
        let parked = vm
            .node()
            .spawn_process(CoreProcessSpec::async_fn(move |ctx| async move {
                let capture = PanicsOnDrop;
                let _ = parked_tx.send(());
                let _ = ctx.recv_raw().await;
                drop(capture);
            }))
            .expect("parked future");
        rx.recv_timeout(TIMEOUT).expect("parked future runs");
        let waiting = vm
            .node()
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                let _ = tx.send(());
                let _ = ctx.recv_raw(Duration::from_secs(20));
                Ok(())
            }))
            .expect("thread home");
        rx.recv_timeout(TIMEOUT).expect("thread home runs");
        let pid = waiting.raw_pid();
        let started = std::time::Instant::now();
        let _ = vm.stop();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "stop waited for the thread home's receive to time out"
        );
        assert!(!dir.is_alive(pid), "a resident of a stopped pool is gone");
        assert!(
            !dir.is_alive(parked.raw_pid()),
            "a resident of a stopped pool is gone"
        );
    }

    /// A panic whose payload panics again as it is dropped still ends only the
    /// panicking process; the scheduler thread keeps running the others.
    #[test]
    fn a_panic_payload_that_panics_on_drop_stays_contained() {
        struct PanicsOnDrop;
        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                panic!("payload dropped");
            }
        }

        let vm =
            Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("Rust-only VM");
        let _doomed = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                std::panic::panic_any(PanicsOnDrop)
            }))
            .expect("panicking process");
        let (tx, rx) = mpsc::channel();
        let _after = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let _ = tx.send(());
                Ok(())
            }))
            .expect("second process");
        rx.recv_timeout(TIMEOUT)
            .expect("the scheduler still runs processes");
    }

    /// Spawns an async process that waits until `started`, then sets `seen`.
    fn spawn_flag_setter(vm: &Vm, started: &Arc<AtomicBool>, seen: &Arc<AtomicBool>) {
        let (started, seen) = (Arc::clone(started), Arc::clone(seen));
        let _ = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                while !started.load(Ordering::SeqCst) {
                    ctx.sleep(Duration::from_millis(1)).await;
                }
                seen.store(true, Ordering::SeqCst);
                Ok(())
            }))
            .expect("flag setter");
    }

    /// A fiber making host call after host call still lets another process
    /// on its one scheduler run between them.
    #[test]
    fn a_chain_of_native_fiber_applies_shares_the_scheduler() {
        let vm =
            Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("Rust-only VM");
        let (started, seen) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        spawn_flag_setter(&vm, &started, &seen);
        let (tx, rx) = mpsc::channel();
        let (fiber_started, fiber_seen) = (Arc::clone(&started), Arc::clone(&seen));
        let _fiber = vm
            .node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                fiber_started.store(true, Ordering::SeqCst);
                let mut rounds = 0_u32;
                while !fiber_seen.load(Ordering::SeqCst) && rounds < 100_000 {
                    fiber.trap_exit(rounds.is_multiple_of(2));
                    rounds += 1;
                }
                let _ = tx.send(fiber_seen.load(Ordering::SeqCst));
                Ok(())
            }))
            .expect("fiber home");
        assert_eq!(rx.recv_timeout(TIMEOUT), Ok(true), "the other process ran");
    }

    struct ApplyChainService {
        pending: Option<CoreDeferredReply>,
        started: Arc<AtomicBool>,
        seen: Arc<AtomicBool>,
        rounds: u32,
    }

    impl CoreTypedService for ApplyChainService {
        type CallReq = i64;
        type CallReply = bool;
        type CastMsg = ();

        fn handle_call(
            &mut self,
            from: GenCallFrom,
            _req: i64,
            ctx: &mut CoreServiceCtx<'_>,
        ) -> CoreCallReply<bool> {
            self.pending = Some(ctx.defer(from));
            self.started.store(true, Ordering::SeqCst);
            ctx.request_apply_beam::<i64>("absent_module", "absent_function", &[], true)
                .expect("schedule apply");
            CoreCallReply::Defer
        }

        fn on_apply_complete(&mut self, _outcome: BoundaryOutcome, ctx: &mut CoreServiceCtx<'_>) {
            self.rounds += 1;
            if !self.seen.load(Ordering::SeqCst) && self.rounds < 100_000 {
                ctx.request_apply_beam::<i64>("absent_module", "absent_function", &[], true)
                    .expect("schedule apply");
            } else if let Some(waiter) = self.pending.take() {
                let _ = ctx.reply_deferred(waiter, &self.seen.load(Ordering::SeqCst));
            }
        }
    }

    /// A service that asks for another apply from each apply's continuation
    /// still lets another process on its one scheduler run between them.
    #[test]
    fn a_chain_of_native_service_applies_shares_the_scheduler() {
        let vm =
            Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).expect("Rust-only VM");
        let (started, seen) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let service = vm
            .node()
            .core()
            .spawn_service(
                ApplyChainService {
                    pending: None,
                    started: Arc::clone(&started),
                    seen: Arc::clone(&seen),
                    rounds: 0,
                },
                None,
            )
            .expect("service");
        spawn_flag_setter(&vm, &started, &seen);
        let seen_reply: bool = service
            .call_blocking(&1_i64, TIMEOUT)
            .expect("deferred reply");
        assert!(seen_reply, "the other process ran");
        let _ = service.exit("kill");
    }
}

#[cfg(test)]
mod signal_settlement_tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use dreamvm_core_actor::{
        Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, PidSlotDirectory,
        SignalEnvelope,
    };
    use dreamvm_core_heap::{OriginAlloc, Processes};
    use dreamvm_core_word::{ATOM_UNDEFINED, AtomTable, RawWord};
    use dreamvm_resources::core_resource::CoreResourceOwnerRegistry;

    use super::NativeShardState;
    use dreamvm_core_actor::ProcessEffect;

    struct IdleBody;
    impl AsyncActorBody for IdleBody {
        fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            AsyncPoll::WaitRecv
        }
    }

    /// Signals already drained behind a terminating exit signal in the same
    /// batch (`Monitor`, `Link`, `ProcessInfoRequest`) must be settled as
    /// post-exit responses (`DOWN(noproc)`, `EXIT(noproc)`, `undefined`)
    /// rather than dropped on the floor.
    #[test]
    fn termination_settles_remaining_signals_in_drained_batch() {
        let atoms = Arc::new(AtomTable::new());
        let atom_kill = atoms.intern("kill");
        let atom_killed = atoms.intern("killed");
        let atom_noproc = atoms.intern("noproc");
        let atom_boom = atoms.intern("boom");
        let dir = PidSlotDirectory::new(1, atom_kill, atom_killed, atom_noproc);
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let results = Arc::new(Mutex::new(HashMap::new()));
        let mut shard =
            NativeShardState::new(0, Arc::clone(&dir), Arc::clone(&atoms), owners, results);

        let (_s0, victim_pid, victim_slot) = dir.try_reserve_pid_round_robin().expect("victim");
        let (_s1, mon_pid, mon_slot) = dir.try_reserve_pid_round_robin().expect("monitor observer");
        let (_s2, link_pid, link_slot) = dir.try_reserve_pid_round_robin().expect("link peer");
        let (_s3, info_pid, info_slot) = dir.try_reserve_pid_round_robin().expect("info requester");

        shard.ensure_slot(victim_slot);
        shard.slots[victim_slot as usize] = Some(Actor::new_rust_async(
            victim_pid,
            Box::new(IdleBody),
            64,
            64,
        ));

        // Queue a terminating exit signal followed by Monitor, Link, and
        // ProcessInfoRequest in one drain batch before the shard drains them.
        assert!(dir.send_signal(
            victim_pid,
            SignalEnvelope::Exit {
                from: mon_pid,
                reason: DetachedTerm::immediate(RawWord::atom(atom_boom)),
                linked: false,
                direct_kill: false,
                seq_token: None,
            },
        ));
        assert!(dir.send_signal(
            victim_pid,
            SignalEnvelope::Monitor {
                observer: mon_pid,
                monitor_ref: 42,
                named_target_atom: 0,
            },
        ));
        assert!(dir.send_signal(victim_pid, SignalEnvelope::Link { from: link_pid }));
        assert!(dir.send_signal(
            victim_pid,
            SignalEnvelope::ProcessInfoRequest {
                requester: info_pid,
                items: DetachedTerm::immediate(RawWord::nil()),
                arity: 1,
            },
        ));

        shard.drain_spawns_and_signals();

        assert!(!dir.is_alive(victim_pid), "victim terminated");

        let drain_slot = |slot_idx: u32| {
            let ps = dir.shards[0].slot_arc(slot_idx).expect("slot");
            let mut out: Vec<SignalEnvelope, OriginAlloc<Processes>> =
                Vec::new_in(OriginAlloc::new());
            ps.drain_into(&mut out);
            out
        };

        let mon_sigs = drain_slot(mon_slot);
        assert!(
            mon_sigs.iter().any(|s| matches!(
                s,
                SignalEnvelope::Down {
                    monitor_ref: 42,
                    dead_pid,
                    reason,
                    ..
                } if *dead_pid == victim_pid && reason.as_atom() == Some(atom_noproc)
            )),
            "queued Monitor must receive DOWN with noproc, got: {mon_sigs:?}"
        );

        let link_sigs = drain_slot(link_slot);
        assert!(
            link_sigs.iter().any(|s| matches!(
                s,
                SignalEnvelope::Exit {
                    from,
                    reason,
                    linked: true,
                    ..
                } if *from == victim_pid && reason.as_atom() == Some(atom_noproc)
            )),
            "queued Link must receive EXIT with noproc, got: {link_sigs:?}"
        );

        let info_sigs = drain_slot(info_slot);
        assert!(
            info_sigs.iter().any(|s| matches!(
                s,
                SignalEnvelope::ProcessInfoReply { result }
                    if result.as_atom() == Some(ATOM_UNDEFINED)
            )),
            "queued ProcessInfoRequest must receive undefined, got: {info_sigs:?}"
        );
    }

    /// A remote monitor is recorded under `nil` after distribution carried the
    /// monitor itself, so the native scheduler sends no local signal for it:
    /// the observer must not see a `DOWN(noproc)` for the bookkeeping target.
    #[test]
    fn record_only_remote_monitor_sends_no_local_down() {
        let atoms = Arc::new(AtomTable::new());
        let atom_kill = atoms.intern("kill");
        let atom_killed = atoms.intern("killed");
        let atom_noproc = atoms.intern("noproc");
        let dir = PidSlotDirectory::new(1, atom_kill, atom_killed, atom_noproc);
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let results = Arc::new(Mutex::new(HashMap::new()));
        let shard = NativeShardState::new(0, Arc::clone(&dir), Arc::clone(&atoms), owners, results);
        let (_shard, observer, observer_slot) =
            dir.try_reserve_pid_round_robin().expect("observer");

        shard.signal_process_effect(
            observer,
            ProcessEffect::Monitor {
                target: RawWord::NIL,
                monitor_ref: 7,
            },
        );
        shard.signal_process_effect(
            observer,
            ProcessEffect::Demonitor {
                target: RawWord::NIL,
                monitor_ref: 7,
            },
        );

        let ps = dir.shards[0].slot_arc(observer_slot).expect("slot");
        let mut out: Vec<SignalEnvelope, OriginAlloc<Processes>> = Vec::new_in(OriginAlloc::new());
        ps.drain_into(&mut out);
        assert!(out.is_empty(), "no local signal expected, got: {out:?}");
    }
}

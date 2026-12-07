//! Polyglot `SchedulerRuntime<D: RuntimeDriver>` (`RealDriver` + deterministic `SimDriver`)
//! driving both BEAM bytecode actors and Rust `AsyncActorBody` actors under unified `Pid`,
//! `ActorTable::send_direct` (`[Option<Actor>]::get_disjoint_mut`), `LocalTimerWheel`,
//! reply-alias tokens, and OTP monitor `{'DOWN', ...}` semantics.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use dreamvm_core_actor::{
    Actor, ActorStatus, ActorTable, AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm,
    ExecutionHome, LocalTimerWheel, OutboundMsg, TimerToken, TurnOutcome, TurnOutcomeView,
    XRegFile, enqueue_down_tuple, enqueue_exit_tuple,
};
use dreamvm_core_code::{CodeModule, CodeServer, NUM_F_REGS};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{ATOM_NORMAL, ATOM_TIMEOUT, AtomTable, RawWord};

use crate::interp::{InterpTurnEnv, run_turn};

/// Pluggable clock and idle-quiescence driver separating deterministic discrete-event
/// simulation (`SimDriver`) from production wall-clock execution (`RealDriver`).
pub trait RuntimeDriver {
    fn now_ms(&self) -> u64;

    /// The instant `now_ms` counts from on a real clock, so a timeout is measured
    /// from the moment it is armed; `None` for a virtual clock.
    fn origin(&self) -> Option<Instant> {
        None
    }

    /// On idle, return the next wheel time to advance to, if this driver advances automatically.
    fn on_quiescent_timers(&mut self, earliest_deadline_ms: Option<u64>) -> Option<u64>;

    /// Synchronizes a virtual clock with the wheel after an explicit advance.
    fn sync_time(&mut self, _now_ms: u64) {}
}

/// Monotonic wall-clock runtime driver (`std::time::Instant`).
pub struct RealDriver {
    boot: Instant,
}

impl Default for RealDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl RealDriver {
    pub fn new() -> Self {
        Self {
            boot: Instant::now(),
        }
    }
}

impl RuntimeDriver for RealDriver {
    #[inline]
    fn now_ms(&self) -> u64 {
        self.boot.elapsed().as_millis() as u64
    }

    fn origin(&self) -> Option<Instant> {
        Some(self.boot)
    }

    #[inline]
    fn on_quiescent_timers(&mut self, _earliest_deadline_ms: Option<u64>) -> Option<u64> {
        None
    }
}

/// Deterministic discrete-event virtual-clock simulation driver: virtual time advances
/// by timer-wheel epochs without any real sleeping.
pub struct SimDriver {
    pub virtual_ms: u64,
    pub auto_advance: bool,
    pub wake_epochs_ms: Vec<u64>,
}

impl SimDriver {
    pub fn new(start_ms: u64, auto_advance: bool) -> Self {
        Self {
            virtual_ms: start_ms,
            auto_advance,
            wake_epochs_ms: Vec::new(),
        }
    }
}

impl RuntimeDriver for SimDriver {
    #[inline(always)]
    fn now_ms(&self) -> u64 {
        self.virtual_ms
    }

    fn on_quiescent_timers(&mut self, earliest_deadline_ms: Option<u64>) -> Option<u64> {
        if !self.auto_advance {
            return None;
        }
        self.sync_time(earliest_deadline_ms?);
        let target = self.virtual_ms;
        self.wake_epochs_ms.push(target);
        Some(target)
    }

    fn sync_time(&mut self, now_ms: u64) {
        self.virtual_ms = self.virtual_ms.max(now_ms);
    }
}

/// Single-cache-line fast turn-entry check on `ActorHot` (`0x0A` `cold_flag` + `0x10` `pc`).
#[inline(always)]
pub fn turn_entry_fast_pc(actor: &Actor) -> Option<u32> {
    if actor.hot.cold_flag != 0 {
        return None;
    }
    Some(actor.hot.pc)
}

/// Executes one scheduler turn of `reduction_budget` reductions on `actor`. The 16-byte
/// `TurnOutcome` is returned by value as a scalar pair (in `rax`/`rdx` under the System
/// V AMD64 ABI, with no `sret` spill). The cooperative driver runs BEAM and Rust async
/// homes. Other homes require the sharded runtime.
pub fn poll_actor_turn_with_code(
    actor: &mut Actor,
    reduction_budget: u32,
    code_server: Option<&CodeServer>,
    atoms: Option<&AtomTable>,
    scratch: &mut WorkerScratch,
    timer_wheel: &mut LocalTimerWheel,
) -> TurnOutcome {
    let WorkerScratch {
        xregs,
        fregs,
        outbox,
        ..
    } = scratch;
    actor.hot.reds = reduction_budget;
    let outcome = match &mut actor.exec.home {
        ExecutionHome::Beam(beam) => {
            if let Some(cs) = code_server {
                let heap = &mut actor.exec.heap;
                // Adopt/refresh from the owning CodeServer's literal pool while preserving
                // standalone lowered modules that keep module-local literals outside any pool.
                if heap.lit.is_of(cs.literal_pool()) || heap.lit.len() <= 1 {
                    if heap.lit.version() < cs.literal_version() {
                        heap.adopt_literals(&cs.global_literals());
                    } else {
                        heap.refresh_literals(cs.literal_pool());
                    }
                }
            }
            let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);

            let active_mod: &CodeModule = code_server
                .and_then(|cs| cs.get_by_id(beam.active_mod_id))
                .unwrap_or(&beam.module);
            let mut active_id = beam.active_mod_id;

            let mut env = InterpTurnEnv {
                raising_bif: None,
                self_pid: actor.hot.pid,
                regs: xregs.regs(),
                x_window,
                fregs,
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
                code_server,
                atoms,
                timer_wheel,
                outbox,
            };
            let out = run_turn(&mut env);
            let x_window = env.x_window;
            beam.active_mod_id = active_id;
            if let Some(module) = code_server.and_then(|cs| cs.get_arc_by_id(active_id))
                && !Arc::ptr_eq(&beam.module, module)
            {
                beam.module = Arc::clone(module);
            }
            xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
            actor.hot.y_top = beam.saved_words.len() as u32;
            out
        }
        ExecutionHome::RustAsync(body) => {
            let mut ctx = AsyncTurnCtx {
                pid: actor.hot.pid,
                reply_alias_token: actor.hot.reply_alias_token,
                msg_head: &mut actor.hot.msg_head,
                save_cursor: &mut actor.hot.save_cursor,
                mailbox: &mut actor.exec.mailbox,
                heap: &mut actor.exec.heap,
                timer_wheel,
                outbox,
            };
            match body.poll_turn(&mut ctx) {
                AsyncPoll::Ready(val) => TurnOutcome::completed(val),
                AsyncPoll::Yield => TurnOutcome::YIELD,
                AsyncPoll::WaitRecv => {
                    if actor.exec.mailbox.has_unread(actor.hot.msg_head) {
                        TurnOutcome::YIELD
                    } else {
                        TurnOutcome::WAITING_RECV
                    }
                }
                AsyncPoll::WaitTimerMs(ms) => {
                    let tok = timer_wheel.schedule(ms, actor.hot.pid.0);
                    TurnOutcome::waiting_timer(tok.0)
                }
                AsyncPoll::Fault(code) => TurnOutcome::fault(code),
            }
        }
        // Homes this cooperative runtime does not drive (see the supported list above).
        _ => TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_INSN),
    };

    actor.bill_unpaid_collections();
    let consumed = reduction_budget.saturating_sub(actor.hot.reds);
    let consumed = consumed
        .saturating_add(u32::try_from(actor.take_reductions_overdraft()).unwrap_or(u32::MAX));
    actor.hot.total_reds = actor.hot.total_reds.saturating_add(consumed as u64);
    actor.hot.young_top = actor.exec.heap.young_used() as u32;
    actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;

    match outcome.view() {
        TurnOutcomeView::Completed(val) => {
            actor.hot.status = ActorStatus::Completed;
            actor.hot.x[0] = val;
        }
        TurnOutcomeView::Yield | TurnOutcomeView::Trap | TurnOutcomeView::EnterNative => {
            actor.hot.status = ActorStatus::Runnable;
        }
        TurnOutcomeView::WaitingRecv => {
            actor.hot.status = ActorStatus::WaitingRecv;
        }
        TurnOutcomeView::WaitingNative => {
            actor.hot.status = ActorStatus::WaitingNative;
        }
        TurnOutcomeView::WaitingTimer(tok_raw) => {
            actor.hot.active_timer = TimerToken(tok_raw);
            actor.hot.status = ActorStatus::WaitingTimer;
        }
        TurnOutcomeView::Fault(code) => {
            actor.hot.status = ActorStatus::Faulted;
            actor
                .exec
                .cold_suspended
                .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
                .fault_code = code;
        }
    }
    outcome
}

/// Reusable per-worker scratch buffers and register files.
pub struct WorkerScratch {
    pub xregs: XRegFile,
    pub fregs: [f64; NUM_F_REGS],
    pub outbox: Vec<OutboundMsg>,
    pub expired_timers: Vec<dreamvm_core_actor::ExpiredTimer>,
    /// Scheduler-local non-atomic BIF sampling tick (`tick = tick.wrapping_sub(1)`, `1-in-4096`).
    pub bif_sample_tick: u32,
}

impl Default for WorkerScratch {
    fn default() -> Self {
        Self {
            xregs: XRegFile::new(),
            fregs: [0.0; NUM_F_REGS],
            outbox: Vec::new(),
            expired_timers: Vec::new(),
            bif_sample_tick: 0,
        }
    }
}

/// Cooperative single-scheduler runtime for BEAM and Rust async homes.
pub struct SchedulerRuntime<D: RuntimeDriver> {
    pub driver: D,
    pub code_server: CodeServer,
    pub atoms: AtomTable,
    pub actors: ActorTable,
    pub run_queue: VecDeque<RawWord>,
    pub timer_wheel: LocalTimerWheel,
    pub scratch: WorkerScratch,
}

impl<D: RuntimeDriver> SchedulerRuntime<D> {
    pub fn new(driver: D) -> Self {
        let now_ms = driver.now_ms();
        let mut timer_wheel = LocalTimerWheel::new(now_ms);
        if let Some(origin) = driver.origin() {
            timer_wheel.set_origin(origin);
        }
        Self {
            driver,
            code_server: CodeServer::new(),
            atoms: AtomTable::with_bootstrap(),
            actors: ActorTable::new(),
            run_queue: VecDeque::new(),
            timer_wheel,
            scratch: WorkerScratch::default(),
        }
    }

    pub fn spawn_beam(
        &mut self,
        module: Arc<CodeModule>,
        arg0: RawWord,
        young_cap: usize,
        old_cap: usize,
    ) -> RawWord {
        let pid = self.actors.alloc_pid();
        let literals = if module.literal_pool.len() <= 1 {
            self.code_server.global_literals()
        } else {
            module.literal_pool.clone()
        };
        let heap = RegionOwner::with_literals(young_cap, old_cap, literals);
        let mut actor = Actor::new_beam_with_heap(pid, module, heap);
        // A tight young capacity is this process's `min_heap_size`, as `spawn_opt` sets it.
        actor
            .exec
            .cold_suspended
            .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
            .min_heap_size = young_cap as u64;
        actor.hot.x[0] = arg0;
        self.actors.insert(actor);
        self.run_queue.push_back(pid);
        pid
    }

    pub fn spawn_rust_async(
        &mut self,
        body: Box<dyn AsyncActorBody>,
        young_cap: usize,
        old_cap: usize,
    ) -> RawWord {
        let pid = self.actors.alloc_pid();
        let actor = Actor::new_rust_async(pid, body, young_cap, old_cap);
        self.actors.insert(actor);
        self.run_queue.push_back(pid);
        pid
    }

    pub fn monitor(&mut self, observer_pid: RawWord, target_pid: RawWord) -> Option<u64> {
        let noproc = self.atoms.intern("noproc");
        let (mon_ref, woke) =
            self.actors
                .monitor_direct(observer_pid, target_pid, noproc, &mut self.timer_wheel)?;
        if woke {
            self.run_queue.push_back(observer_pid);
        }
        Some(mon_ref)
    }

    pub fn link(&mut self, pid_a: RawWord, pid_b: RawWord) -> bool {
        let live = |pid| {
            self.actors.get(pid).is_some_and(|actor| {
                !matches!(
                    actor.hot.status,
                    ActorStatus::Completed | ActorStatus::Faulted
                )
            })
        };
        if !live(pid_a) || !live(pid_b) {
            return false;
        }
        self.actors.link_direct(pid_a, pid_b)
    }

    /// Installs a host-enforced [`dreamvm_core_bif::SandboxPolicy`] on this runtime's [`CodeServer`].
    pub fn set_sandbox_policy(&mut self, policy: dreamvm_core_bif::SandboxPolicy) {
        self.code_server.set_sandbox_policy_mut(policy);
    }

    /// Installs a monotonic [`dreamvm_core_bif::SandboxSurface`] on this runtime's [`CodeServer`].
    pub fn set_sandbox_surface(&mut self, surface: dreamvm_core_bif::SandboxSurface) {
        self.code_server.set_sandbox_surface_mut(surface);
    }

    /// Returns the active [`dreamvm_core_bif::SandboxPolicy`].
    #[must_use]
    pub fn sandbox_policy(&self) -> dreamvm_core_bif::SandboxPolicy {
        self.code_server.sandbox_policy()
    }

    /// Validates `preemption` against the active [`dreamvm_core_bif::SandboxPolicy`] and fuel configuration.
    pub fn validate_fuel_and_preemption(
        &self,
        preemption: dreamvm_core_actor::SlicePreemptionPolicy,
        has_fuel: bool,
    ) -> Result<(), dreamvm_core_bif::SandboxPolicyError> {
        self.code_server.sandbox_policy().validate_preemption(
            preemption == dreamvm_core_actor::SlicePreemptionPolicy::Cooperative,
            has_fuel,
        )
    }

    /// Checked version of [`SchedulerRuntime::run_until_quiescent`].
    ///
    /// The check is policy admission only:
    /// [`dreamvm_core_bif::SandboxPolicy::validate_preemption`] rejects `Cooperative`
    /// slicing when finite fuel is configured (`has_fuel` or the policy's own `max_fuel`)
    /// below [`dreamvm_core_bif::SandboxSurface::TrustedNode`]. Each turn then runs the
    /// effective budget: `reduction_budget` as requested on a trusted [`CodeServer`],
    /// clamped to `<= 4,000` reductions on an untrusted one, for at most `max_turns`
    /// turns. The method carries no cumulative fuel balance; a caller that needs a
    /// cumulative fuel limit owns that accounting (the fuel-owning driver API reports
    /// it as `ClusterFuelStep::FuelExhausted`).
    pub fn run_until_quiescent_checked(
        &mut self,
        reduction_budget: u32,
        max_turns: usize,
        preemption: dreamvm_core_actor::SlicePreemptionPolicy,
        has_fuel: bool,
    ) -> Result<usize, dreamvm_core_bif::SandboxPolicyError> {
        self.validate_fuel_and_preemption(preemption, has_fuel)?;
        let effective_budget = if self.code_server.is_sandbox_trusted() {
            reduction_budget
        } else {
            reduction_budget.clamp(1, 4_000)
        };
        Ok(self.run_until_quiescent(effective_budget, max_turns))
    }

    /// Runs ready actors until `run_queue` drains (and, when `driver` advances timers on
    /// quiescence like `SimDriver`, jumps across timer epochs until no runnable or timed
    /// actors remain or `max_turns` is reached).
    /// With `RealDriver`, call [`Self::advance_time`] with the current driver time to settle timers.
    pub fn run_until_quiescent(&mut self, reduction_budget: u32, max_turns: usize) -> usize {
        let mut turns = 0;
        while turns < max_turns {
            let Some(pid) = self.run_queue.pop_front() else {
                let earliest = self.timer_wheel.earliest_active_deadline();
                if let Some(target_ms) = self.driver.on_quiescent_timers(earliest) {
                    self.settle_timers(target_ms);
                    if !self.run_queue.is_empty() {
                        continue;
                    }
                }
                break;
            };

            let Some(&slot) = self.actors.pid_to_slot.get(&pid.0) else {
                continue;
            };
            let outcome = {
                let Some(actor) = self.actors.slots[slot].as_mut() else {
                    continue;
                };
                if actor.hot.status != ActorStatus::Runnable {
                    continue;
                }
                self.scratch.outbox.clear();
                let real_origin = self.driver.origin();
                let turn_start_ns = real_origin.map(|o| o.elapsed().as_nanos() as u64);
                let sample_guard = real_origin.map(|_| {
                    crate::beam_ops::enter_real_turn_bif_sampling(self.scratch.bif_sample_tick)
                });
                let out = poll_actor_turn_with_code(
                    actor,
                    reduction_budget,
                    Some(&self.code_server),
                    Some(&self.atoms),
                    &mut self.scratch,
                    &mut self.timer_wheel,
                );
                let last_bif = if let Some(guard) = sample_guard {
                    let (new_tick, last) = guard.finish();
                    self.scratch.bif_sample_tick = new_tick;
                    last
                } else {
                    None
                };
                if let (Some(origin), Some(start_ns)) = (real_origin, turn_start_ns) {
                    let elapsed_ns = (origin.elapsed().as_nanos() as u64).saturating_sub(start_ns);
                    if elapsed_ns > dreamvm_core_bif::registry::SLICE_OVERRUN_THRESHOLD_NS {
                        // Reported, never billed: reductions do not depend on host timing.
                        let had_reds_left = actor.hot.reds > 0;
                        if let Some((slot_id, already_counted)) = last_bif
                            && let Some(warn) =
                                dreamvm_core_bif::registry::CoreBifRegistry::record_turn_slice_overrun(
                                    slot_id,
                                    elapsed_ns,
                                    had_reds_left,
                                    !already_counted,
                                )
                        {
                            crate::beam_ops::emit_fairness_warning(&warn);
                        }
                    }
                }
                out
            };
            turns += 1;

            // Drain the turn's outbox through `ActorTable::send_direct`. Distinct resident
            // actors deliver via `[Option<Actor>]::get_disjoint_mut` (self-sends push the
            // actor-owned value, absent senders have their own admission branch); the
            // returned boolean only says whether to queue the destination for waking.
            for i in 0..self.scratch.outbox.len() {
                let msg = self.scratch.outbox[i];
                if self.actors.send_direct(
                    msg.from_pid,
                    msg.target_pid,
                    msg.payload,
                    &mut self.timer_wheel,
                ) {
                    self.run_queue.push_back(msg.target_pid);
                }
            }

            match outcome.view() {
                TurnOutcomeView::Completed(_) | TurnOutcomeView::Fault(_) => {
                    let fault = if let TurnOutcomeView::Fault(code) = outcome.view() {
                        Some(code)
                    } else {
                        None
                    };
                    self.settle_exit(pid, fault);
                }
                TurnOutcomeView::Yield | TurnOutcomeView::Trap | TurnOutcomeView::EnterNative => {
                    self.run_queue.push_back(pid);
                }
                TurnOutcomeView::WaitingNative => {}
                TurnOutcomeView::WaitingRecv | TurnOutcomeView::WaitingTimer(_) => {
                    if let Some(actor) = self.actors.slots[slot].as_mut() {
                        let mut probe_cur = actor.hot.save_cursor;
                        if actor
                            .exec
                            .mailbox
                            .peek_at_cursor(actor.hot.msg_head, &mut probe_cur)
                            .is_some()
                        {
                            if actor.hot.active_timer.is_some() {
                                let _ = self.timer_wheel.cancel(actor.hot.active_timer);
                                actor.hot.active_timer = TimerToken::NONE;
                            }
                            actor.hot.status = ActorStatus::Runnable;
                            self.run_queue.push_back(pid);
                        }
                    }
                }
            }
        }
        turns
    }

    fn settle_exit(&mut self, pid: RawWord, fault: Option<u32>) {
        let initial_reason = match fault {
            None => DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
            Some(code) => {
                let actor = self.actors.get_mut(pid).expect("exiting actor is resident");
                crate::cluster::extract_actor_fault_reason(actor, &self.atoms, code, usize::MAX)
                    .expect("an unbounded copy is never too large")
            }
        };
        let is_normal = matches!(
            initial_reason,
            DetachedTerm::Immediate(w) if w == RawWord::atom(ATOM_NORMAL)
        );
        let mut pending = Vec::new();
        let mut next = Some(pid);
        while let Some(pid) = next {
            let actor = self.actors.get_mut(pid).expect("exiting actor is resident");
            let links = std::mem::replace(&mut actor.exec.links, Vec::new_in(OriginAlloc::new()));
            let monitors =
                std::mem::replace(&mut actor.exec.monitors, Vec::new_in(OriginAlloc::new()));
            if actor.hot.active_timer.is_some() {
                self.timer_wheel.cancel(actor.hot.active_timer);
                actor.hot.active_timer = TimerToken::NONE;
            }
            for linked in links {
                let Some(peer) = self.actors.get_mut(linked) else {
                    continue;
                };
                peer.exec.links.retain(|&p| p != pid);
                if matches!(
                    peer.hot.status,
                    ActorStatus::Completed | ActorStatus::Faulted
                ) {
                    continue;
                }
                if peer.hot.trap_exit {
                    let reason_word = initial_reason.materialize_into(&mut peer.exec.heap);
                    if enqueue_exit_tuple(peer, pid, reason_word, &mut self.timer_wheel) {
                        self.run_queue.push_back(linked);
                    }
                } else if !is_normal && let Some(code) = fault {
                    peer.hot.status = ActorStatus::Faulted;
                    peer.exec
                        .cold_suspended
                        .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
                        .fault_code = code;
                    pending.push(linked);
                }
            }
            for mon in monitors {
                if let Some(obs) = self.actors.get_mut(mon.observer_pid)
                    && !matches!(
                        obs.hot.status,
                        ActorStatus::Completed | ActorStatus::Faulted
                    )
                {
                    let reason_word = initial_reason.materialize_into(&mut obs.exec.heap);
                    if enqueue_down_tuple(
                        obs,
                        mon.monitor_ref,
                        pid,
                        reason_word,
                        &mut self.timer_wheel,
                    ) {
                        self.run_queue.push_back(mon.observer_pid);
                    }
                }
            }
            next = pending.pop();
        }
    }

    /// Advances the wheel and virtual clock to `target_ms`. A timer wake clears the reply alias,
    /// resumes BEAM `receive ... after` at its timeout instruction, or enqueues `timeout` for a
    /// Rust async actor.
    pub fn advance_time(&mut self, target_ms: u64) {
        self.settle_timers(target_ms);
        self.driver.sync_time(self.timer_wheel.current_ms);
    }

    fn settle_timers(&mut self, target_ms: u64) {
        self.scratch.expired_timers.clear();
        self.timer_wheel
            .advance_tagged_to(target_ms, &mut self.scratch.expired_timers);
        for i in 0..self.scratch.expired_timers.len() {
            let expired = self.scratch.expired_timers[i];
            let pid = expired.pid;
            // Another timer of the process may still be armed; only the one it
            // waits on ends its wait.
            if let Some(actor) = self.actors.get_mut(pid)
                && actor.hot.status == ActorStatus::WaitingTimer
                && actor.hot.active_timer == expired.token
            {
                actor.hot.active_timer = TimerToken::NONE;
                actor.invalidate_reply_alias();
                let is_beam_wait_timeout = match &actor.exec.home {
                    ExecutionHome::Beam(beam) => {
                        let m = self
                            .code_server
                            .get_by_id(beam.active_mod_id)
                            .unwrap_or(&beam.module);
                        m.insns.get(actor.hot.pc as usize).is_some_and(|insn| {
                            insn.op_byte() == dreamvm_core_code::Opcode::BWaitTimeout as u8
                        })
                    }
                    _ => false,
                };
                if is_beam_wait_timeout {
                    actor.hot.pc = actor.hot.pc.saturating_add(1);
                } else {
                    actor.exec.mailbox.push_back(RawWord::atom(ATOM_TIMEOUT));
                }
                actor.hot.status = ActorStatus::Runnable;
                self.run_queue.push_back(pid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Return(AsyncPoll);

    impl AsyncActorBody for Return {
        fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            self.0
        }
    }

    #[test]
    fn cooperative_manual_advance_updates_the_virtual_clock() {
        let mut runtime = SchedulerRuntime::new(SimDriver::new(10, false));
        runtime.advance_time(20);
        runtime.advance_time(15);
        assert_eq!(runtime.timer_wheel.current_ms, 20);
        assert_eq!(runtime.driver.now_ms(), 20);
    }

    #[test]
    fn only_the_awaited_timer_ends_a_cooperative_wait() {
        let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
        let pid = runtime.spawn_rust_async(Box::new(Return(AsyncPoll::WaitTimerMs(100))), 16, 16);
        runtime.run_until_quiescent(100, 1);
        let status = |runtime: &SchedulerRuntime<SimDriver>| {
            runtime.actors.get(pid).expect("waiting actor").hot.status
        };
        assert_eq!(status(&runtime), ActorStatus::WaitingTimer);
        runtime.timer_wheel.schedule(5, pid.0);
        runtime.advance_time(10);
        assert_eq!(status(&runtime), ActorStatus::WaitingTimer);
        runtime.advance_time(100);
        assert_eq!(status(&runtime), ActorStatus::Runnable);
    }

    #[test]
    fn cooperative_exit_retires_links_and_notifies_trapping_peer() {
        let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
        let watcher =
            runtime.spawn_rust_async(Box::new(Return(AsyncPoll::WaitTimerMs(100))), 16, 16);
        let peer =
            runtime.spawn_rust_async(Box::new(Return(AsyncPoll::Ready(RawWord::NIL))), 16, 16);
        runtime.actors.get_mut(watcher).unwrap().hot.trap_exit = true;
        assert!(runtime.link(watcher, peer));
        assert_eq!(runtime.run_until_quiescent(100, 2), 2);
        let actor = runtime.actors.get(watcher).unwrap();
        assert!(actor.exec.links.is_empty());
        assert!(runtime.actors.get(peer).unwrap().exec.links.is_empty());
        assert_eq!(actor.hot.status, ActorStatus::Runnable);
        assert_eq!(actor.hot.active_timer, TimerToken::NONE);
        let message = actor.exec.mailbox.entries[0];
        actor
            .exec
            .heap
            .with_turn_read(message, |read, word| {
                assert_eq!(
                    read.tuple_element_1based(word, 1).unwrap().as_atom(),
                    Some(dreamvm_core_word::ATOM_EXIT_UPPER)
                );
                assert_eq!(read.tuple_element_1based(word, 2).unwrap().raw(), peer);
                assert_eq!(
                    read.tuple_element_1based(word, 3).unwrap().as_atom(),
                    Some(ATOM_NORMAL)
                );
            })
            .unwrap();
    }

    #[test]
    fn cooperative_link_fault_reaches_peers_once() {
        let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
        let first = runtime.spawn_rust_async(Box::new(Return(AsyncPoll::Fault(77))), 16, 16);
        let next = runtime.spawn_rust_async(Box::new(Return(AsyncPoll::WaitRecv)), 16, 16);
        let last = runtime.spawn_rust_async(Box::new(Return(AsyncPoll::WaitRecv)), 16, 16);
        assert!(runtime.link(first, next));
        assert!(runtime.link(next, last));
        assert!(runtime.link(last, first));
        assert_eq!(runtime.run_until_quiescent(100, 10), 1);
        for pid in [first, next, last] {
            let actor = runtime.actors.get(pid).unwrap();
            assert_eq!(actor.hot.status, ActorStatus::Faulted);
            assert_eq!(actor.exec.cold_suspended.as_ref().unwrap().fault_code, 77);
            assert!(actor.exec.links.is_empty());
        }
    }

    #[test]
    fn cooperative_monitor_delivers_decoded_beam_exit_reason() {
        struct ScratchGuard(std::path::PathBuf);
        impl Drop for ScratchGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let scratch = std::env::temp_dir().join(format!(
            "dreamvm_coop_mon_exit_{}_{}",
            std::process::id(),
            dreamvm_core_actor::alloc_kernel_ref_id()
        ));
        std::fs::create_dir(&scratch).unwrap();
        let _guard = ScratchGuard(scratch.clone());
        let src_path = scratch.join("coop_exit_probe.erl");
        std::fs::write(
            &src_path,
            "-module(coop_exit_probe).\n\
             -export([die/1]).\n\
             -compile({no_inline, [id/1]}).\n\
             id(X) -> X.\n\
             die(Tag) -> erlang:exit(id(Tag)).\n",
        )
        .unwrap();
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP installation required");
        let erlc = otp.executable("erlc").expect("erlc executable");
        let status = std::process::Command::new(erlc)
            .args(["-o", scratch.to_str().unwrap(), src_path.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success(), "erlc must compile coop_exit_probe.erl");
        let beam = std::fs::read(scratch.join("coop_exit_probe.beam")).unwrap();
        drop(_guard);

        let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
        let boom_atom = runtime.atoms.intern("boom");
        let loaded =
            dreamvm_core_code::beam_loader::load_beam_module(&beam, &runtime.atoms).unwrap();
        let entry_pc = loaded
            .find_export(runtime.atoms.intern("die"), 1)
            .expect("die/1 export");
        let module = runtime.code_server.register_module(loaded);

        let observer = runtime.spawn_rust_async(Box::new(Return(AsyncPoll::WaitRecv)), 64, 64);
        let target = runtime.spawn_beam(module, RawWord::atom(boom_atom), 64, 64);
        runtime.actors.get_mut(target).unwrap().hot.pc = entry_pc;

        let regular_before = dreamvm_core_actor::alloc_kernel_ref_id();
        let mon_ref = runtime
            .monitor(observer, target)
            .expect("monitor installed");
        let regular_after = dreamvm_core_actor::alloc_kernel_ref_id();
        assert!(regular_before < mon_ref && mon_ref < regular_after);

        runtime.run_until_quiescent(1_000, 16);

        let obs_actor = runtime.actors.get(observer).unwrap();
        let down = obs_actor
            .exec
            .mailbox
            .entries
            .first()
            .copied()
            .expect("observer received DOWN tuple");
        obs_actor
            .exec
            .heap
            .with_turn_read(down, |read, word| {
                assert_eq!(
                    read.tuple_element_1based(word, 1).unwrap().as_atom(),
                    Some(dreamvm_core_word::ATOM_DOWN)
                );
                let ref_w = read.tuple_element_1based(word, 2).unwrap().raw();
                assert_eq!(
                    dreamvm_core_actor::read_local_ref_id(&obs_actor.exec.heap, ref_w),
                    Some(mon_ref)
                );
                assert_eq!(
                    read.tuple_element_1based(word, 3).unwrap().as_atom(),
                    Some(dreamvm_core_word::ATOM_PROCESS)
                );
                assert_eq!(read.tuple_element_1based(word, 4).unwrap().raw(), target);
                assert_eq!(
                    read.tuple_element_1based(word, 5).unwrap().as_atom(),
                    Some(boom_atom),
                    "DOWN reason must carry decoded BEAM exit reason `boom`, not a fault code"
                );
            })
            .unwrap();
    }
}

//! Actor call/procs/GC tracing (`erlang:trace/3`, `erlang:trace_pattern/2,3`, `erlang:trace_info/2`),
//! process name registry BIFs (`register/2`, `unregister/1`, `whereis/1`, `registered/0`), and
//! Lamport-clock causal `seq_trace` (`erlang:seq_trace/2`, `seq_trace_info/1`, `seq_trace_print/1,2`).

use std::sync::Arc;

use dreamvm_core_actor::{
    ActorSeqToken, DetachedSeqTraceToken, DetachedTerm, ReturnHookAction, ReturnTrace,
    ReturnTraceHook, TurnOutcome, actor_trace_flags, apply_trace_flags, gate_bits,
    seq_trace_flags::{
        SEQ_MON_TS, SEQ_PRINT, SEQ_RECEIVE, SEQ_SEND, SEQ_STRICT_MON_TS, SEQ_TIMESTAMP,
    },
    unpack_alias_ref_id,
};
use dreamvm_core_code::breakpoints::{BreakClasses, BreakOp, BreakpointChange, TraceMatch};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::ets_full::DetachedRow;
use dreamvm_core_heap::match_spec::{
    CompiledTraceMatchSpec, Host, LocalProcess, Permissions, TraceAnswer, TraceChange,
};
use dreamvm_core_heap::region::HeapErr;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEF, ATOM_UNDEFINED, AtomTable,
    RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE,
};

use crate::beam_ops::{
    alloc_cons_gc, alloc_tuple_gc, bool_word, ensure_cold_state, eq_exact, raise_beam_error,
    raise_bif_cause, raise_bif_error_with_frame, unpack_proper_list,
};
use crate::cluster::{KernelTurnCtx, KernelTurnEvent};
use crate::interp::{InterpTurnEnv, exceeds_max_heap_kill, gc_turn_roots, gc_turn_roots_full};
use dreamvm_core_actor::trace_registry::{
    PortCallProfileSnapshot, SystemProfileSpec, is_module_tracer,
};

/// OTP's 64-bit small integers span `-2^59 ..= 2^59 - 1` (60 bits); DREAM's own smalls
/// are wider, so `seq_trace` counters check OTP's range explicitly.
const OTP_SMALL_BITS: u32 = 60;

/// `w` as an integer when OTP holds it as a small (`is_small`), not a bignum.
fn otp_small(w: RawWord) -> Option<i64> {
    let n = w.as_small()?;
    let limit = 1i64 << (OTP_SMALL_BITS - 1);
    (-limit..limit).contains(&n).then_some(n)
}

/// `unsigned_val` of an OTP small: the 60-bit pattern a `seq_trace` counter holds.
fn seq_counter_of(w: RawWord) -> Option<u64> {
    otp_small(w).map(|n| (n as u64) & ((1u64 << OTP_SMALL_BITS) - 1))
}

/// `make_small` of a `seq_trace` counter: its low 60 bits, sign-extended.
fn seq_counter_word(v: u64) -> RawWord {
    let shift = 64 - OTP_SMALL_BITS;
    RawWord::small(((v << shift) as i64) >> shift)
}

/// Every session tracing the running process for `bit` (legacy first), excluding a
/// tracer that is the process itself, as `(session, flags, tracer)`.
fn own_tracers(env: &InterpTurnEnv<'_, '_>, bit: u32) -> Vec<(Option<i64>, u32, RawWord)> {
    env.cold_suspended.as_deref().map_or_else(Vec::new, |c| {
        dreamvm_core_actor::tracers_with(c, bit)
            .filter(|&(_, _, tr)| tr != env.self_pid)
            .collect()
    })
}

/// One session's `(flags, tracer)` on the running process.
fn session_entry(
    cold: &dreamvm_core_actor::ColdSuspendedState,
    session: Option<i64>,
) -> Option<(u32, RawWord)> {
    match session {
        None => cold.tracer_pid.map(|tr| (cold.trace_flags, tr)),
        Some(id) => cold
            .session_tracers
            .iter()
            .find(|t| t.session == id)
            .map(|t| (t.flags, t.tracer)),
    }
}

/// The timestamp `trace_flags` ask for, read now.
fn take_trace_stamp(trace_flags: u32) -> Option<dreamvm_core_actor::TraceStamp> {
    use dreamvm_core_actor::TraceTs;
    let kind = if (trace_flags & actor_trace_flags::TF_TS_NOW) != 0 {
        TraceTs::Now
    } else if (trace_flags & actor_trace_flags::TF_TS_STRICT) != 0 {
        TraceTs::StrictMonotonic
    } else if (trace_flags & actor_trace_flags::TF_TS_MONO) != 0 {
        TraceTs::Monotonic
    } else {
        return None;
    };
    Some(dreamvm_core_actor::TraceStamp::take(kind))
}

pub(crate) fn build_trace_detached_on_owner(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    tracee_pid: RawWord,
    trace_flags: u32,
    tag_and_rest: &[RawWord],
) -> DetachedTerm {
    let stamp = take_trace_stamp(trace_flags);
    let scheduler = scheduler_of(trace_flags, tracee_pid);
    build_stamped_trace(owner, atoms, tracee_pid, stamp, scheduler, tag_and_rest)
}

/// The scheduler a `scheduler_id` tracer of `tracee` is told: the one making
/// the event (`erts_get_scheduler_id`), which runs the process. Off the
/// scheduler threads, as in a single-threaded VM, it is the process's home.
fn scheduler_of(trace_flags: u32, tracee: RawWord) -> Option<u32> {
    (trace_flags & actor_trace_flags::TF_SCHED_NO != 0).then(|| {
        dreamvm_core_actor::kernel::scheduler_thread::current()
            .or_else(|| tracee.as_pid().map(|(sched, _, _)| u32::from(sched) + 1))
            .unwrap_or(1)
    })
}

/// `{trace, Pid, Tag, ...}`, then the `scheduler`, then `{trace_ts, ..., Ts}`
/// with `stamp` (the order `erl_tracer`'s `trace/5` builds).
fn build_stamped_trace(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    tracee_pid: RawWord,
    stamp: Option<dreamvm_core_actor::TraceStamp>,
    scheduler: Option<u32>,
    tag_and_rest: &[RawWord],
) -> DetachedTerm {
    let mut rest = tag_and_rest.to_vec();
    if let Some(id) = scheduler {
        rest.push(RawWord::small(i64::from(id)));
    }
    let tag_and_rest = rest.as_slice();
    let ts_opt = stamp.map(|s| s.alloc(owner));
    let head_atom = if ts_opt.is_some() {
        atoms.intern("trace_ts")
    } else {
        atoms.intern("trace")
    };
    let arity = 2 + tag_and_rest.len() + usize::from(ts_opt.is_some());
    owner.reserve_young(1 + arity);
    let idx = owner.young_top;
    owner.young[idx] = RawWord::tuple_header(arity);
    owner.young[idx + 1] = RawWord::atom(head_atom);
    owner.young[idx + 2] = tracee_pid;
    for (i, &w) in tag_and_rest.iter().enumerate() {
        owner.young[idx + 3 + i] = w;
    }
    if let Some(ts_w) = ts_opt {
        owner.young[idx + 3 + tag_and_rest.len()] = ts_w;
    }
    owner.young_top = idx + 1 + arity;
    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    DetachedTerm::from_owner(owner, tup)
}

/// Builds `{trace[_ts], Pid, exit, Reason}` during `SchedulerShard::terminate_actor`.
pub fn build_exit_trace_detached(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    tracee_pid: RawWord,
    trace_flags: u32,
    reason: &DetachedTerm,
) -> DetachedTerm {
    let reason_w = reason.materialize_into(owner);
    let exit_atom = RawWord::atom(atoms.intern("exit"));
    build_trace_detached_on_owner(
        owner,
        atoms,
        tracee_pid,
        trace_flags,
        &[exit_atom, reason_w],
    )
}

/// Process-scoped `running_ports` trace flag bit (unused in `actor_trace_flags`).
const TF_RUNNING_PORTS: u32 = 1 << 19;

/// Checks a dynamic session's `#{budget => {max_queue, N}}` cap before a trace
/// message to a local process tracer is staged: the tracer's sampled queue plus
/// the `events` this turn already staged for it. Legacy-session events and
/// port or tracer-module destinations are not budgeted.
pub(crate) fn admit_trace_deliver(
    dir: &dreamvm_core_actor::PidSlotDirectory,
    events: &[KernelTurnEvent],
    session: Option<i64>,
    tracer: RawWord,
) -> bool {
    admit_trace_batch_count(dir, events, 0, session, tracer)
}

/// [`admit_trace_deliver`] for a producer that also holds `batch`, the events
/// it built so far and has not staged yet.
fn admit_trace_batch_count(
    dir: &dreamvm_core_actor::PidSlotDirectory,
    events: &[KernelTurnEvent],
    batch_for_tracer: usize,
    session: Option<i64>,
    tracer: RawWord,
) -> bool {
    let Some(session_id) = session else {
        return true;
    };
    if tracer.as_pid().is_none() {
        return true;
    }
    let mailbox_len = dir.slot_for_pid(tracer).map_or(0, |s| {
        let unread = s.msg_queue_len.load(core::sync::atomic::Ordering::Relaxed);
        let pending = s.pending_signal_len();
        unread.saturating_add(pending) as usize
    });
    let pending_in_turn = events
        .iter()
        .filter(|ev| matches!(ev, KernelTurnEvent::TraceDeliver { tracer: t, .. } if *t == tracer))
        .count()
        + batch_for_tracer;
    dir.trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .try_admit_session_event(
            Some(session_id),
            mailbox_len.saturating_add(pending_in_turn),
        )
}

/// Emits `{trace[_ts], Self, Tag, Data}` when `TF_PROCS` is enabled and `tracer != Self`.
pub fn emit_proc_trace_event(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    tag_name: &str,
    data_word: RawWord,
) {
    if (*kctx.gates & gate_bits::TRACE_PROCS) == 0 {
        return;
    }
    let Some(atoms) = env.atoms else {
        return;
    };
    let tag_w = RawWord::atom(atoms.intern(tag_name));
    for (session, trace_flags, tracer_pid) in own_tracers(env, actor_trace_flags::TF_PROCS) {
        if !admit_trace_deliver(kctx.dir, kctx.events, session, tracer_pid) {
            continue;
        }
        let det = build_trace_detached_on_owner(
            env.heap,
            atoms,
            env.self_pid,
            trace_flags,
            &[tag_w, data_word],
        );
        flush_gc_traces(env, kctx.events);
        kctx.events.push(KernelTurnEvent::TraceDeliver {
            tracer: tracer_pid,
            payload: det,
            has_scheduler_id: Some((trace_flags & actor_trace_flags::TF_SCHED_NO) != 0),
        });
    }
}

/// The [`PortTraceSink`] for a process's call into the port host.
///
/// OTP runs the port in line, so its events reach a process tracer at once,
/// ahead of what the port does next on its own (echoed data, say). A tracer
/// this turn already signals gets them after those signals instead.
///
/// [`PortTraceSink`]: dreamvm_core_actor::port_trace::PortTraceSink
pub struct TurnPortTraces<'k> {
    events: &'k mut Vec<KernelTurnEvent>,
    dir: &'k dreamvm_core_actor::PidSlotDirectory,
}

/// The sink for port traces reported during this turn.
pub fn port_traces<'k>(kctx: &'k mut KernelTurnCtx<'_>) -> TurnPortTraces<'k> {
    TurnPortTraces {
        events: &mut *kctx.events,
        dir: kctx.dir,
    }
}

/// A tracer that is a local process: the only kind a port's events reach at
/// once, by a mailbox push. Port and tracer-module tracers do I/O or run
/// callbacks, so they always wait for the end of the turn.
#[derive(Clone, Copy)]
struct ProcessTracer(RawWord);

impl ProcessTracer {
    fn of(tracer: RawWord) -> Option<Self> {
        tracer.as_pid().map(|_| Self(tracer))
    }
}

impl TurnPortTraces<'_> {
    /// Sends `payload` from `from` to a process tracer at once, or queues it
    /// behind the turn's earlier signals to that tracer.
    fn deliver(
        &mut self,
        from: RawWord,
        tracer: RawWord,
        payload: DetachedTerm,
        has_scheduler_id: Option<bool>,
    ) {
        let now = ProcessTracer::of(tracer).filter(|_| {
            !self
                .events
                .iter()
                .any(|e| e.target().is_none_or(|to| to == tracer))
        });
        match now {
            Some(process) => self.send_now(process, from, payload),
            None => self.events.push(KernelTurnEvent::TraceDeliver {
                tracer,
                payload,
                has_scheduler_id,
            }),
        }
    }

    /// The immediate path: a mailbox push and nothing more, so a port may call
    /// it while it holds its slot lock.
    fn send_now(&self, tracer: ProcessTracer, from: RawWord, payload: DetachedTerm) {
        let _ = self.dir.send_signal(
            tracer.0,
            dreamvm_core_actor::kernel::SignalEnvelope::Message { from, payload },
        );
    }
}

impl dreamvm_core_actor::port_trace::PortTraceSink for TurnPortTraces<'_> {
    fn port_trace(&mut self, trace: dreamvm_core_actor::port_trace::PortTrace) {
        self.deliver(trace.port, trace.tracer, trace.payload, None);
    }
}

/// `{profile, Who, active | inactive, Where, Ts}` (`profile_runnable_proc` and
/// `profile_runnable_port`, erl_trace.c): `Where` is the process's current
/// function, or 0 for a port or a process outside any.
pub(crate) fn profile_message(
    atoms: &AtomTable,
    timestamp: dreamvm_core_actor::trace_registry::ProfileTimestamp,
    who: RawWord,
    active: bool,
    mfa: Option<(u32, u32, u32)>,
) -> DetachedTerm {
    use dreamvm_core_actor::TraceTs;
    use dreamvm_core_actor::trace_registry::ProfileTimestamp;
    let mut owner = RegionOwner::with_capacity(16, 0);
    let where_w = match mfa {
        Some((m, f, a)) => {
            owner.reserve_young(4);
            let idx = owner.young_top;
            owner.young[idx] = RawWord::tuple_header(3);
            owner.young[idx + 1] = RawWord::atom(m);
            owner.young[idx + 2] = RawWord::atom(f);
            owner.young[idx + 3] = RawWord::small(i64::from(a));
            owner.young_top = idx + 4;
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
        }
        None => RawWord::small(0),
    };
    let ts = dreamvm_core_actor::alloc_trace_ts(
        &mut owner,
        match timestamp {
            ProfileTimestamp::Now => TraceTs::Now,
            ProfileTimestamp::Monotonic => TraceTs::Monotonic,
            ProfileTimestamp::StrictMonotonic => TraceTs::StrictMonotonic,
        },
    );
    let status = atoms.intern(if active { "active" } else { "inactive" });
    owner.reserve_young(6);
    let idx = owner.young_top;
    owner.young[idx] = RawWord::tuple_header(5);
    owner.young[idx + 1] = RawWord::atom(atoms.intern("profile"));
    owner.young[idx + 2] = who;
    owner.young[idx + 3] = RawWord::atom(status);
    owner.young[idx + 4] = where_w;
    owner.young[idx + 5] = ts;
    owner.young_top = idx + 6;
    DetachedTerm::from_owner(&mut owner, RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx))
}

/// A signal the running process is about to run in line on an open port, as
/// `system_profile/2` reports it (`try_imm_drv_call` and
/// `finalize_imm_drv_call`, io.c).
pub struct PortCallProfile(PortCallProfileSnapshot);

/// Readies `port` for a signal the running process is about to run on it in
/// line. The turn's queued trace messages for `port` as a tracer go first, as
/// one sender's port signals arrive in order in OTP. The result is the profile
/// report to make once the signal has run.
pub fn before_port_signal(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    port: RawWord,
) -> Option<PortCallProfile> {
    crate::cluster::deliver_queued_port_traces(env, kctx, port);
    PortCallProfile::of(kctx, port)
}

impl PortCallProfile {
    /// The report to make once a signal reaches `port`, when a profile wants
    /// one and `port` is open. Read before the signal, which may close it.
    fn of(kctx: &KernelTurnCtx<'_>, port: RawWord) -> Option<Self> {
        if !kctx
            .dir
            .profiles_port_calls
            .load(std::sync::atomic::Ordering::Relaxed)
            || port.as_port().is_none()
            || !kctx.dir.is_alive_or_open(port)
        {
            return None;
        }
        let spec = Self::registered(kctx)?;
        Some(Self(PortCallProfileSnapshot { spec, port }))
    }

    fn registered(kctx: &KernelTurnCtx<'_>) -> Option<SystemProfileSpec> {
        let registry = kctx.dir.trace_registry.lock();
        let registry = registry.unwrap_or_else(|e| e.into_inner());
        registry.profile.clone()
    }

    /// Keeps the report for a call that parks.
    pub(crate) fn park(self) -> PortCallProfileSnapshot {
        self.0
    }

    /// The report a call made when it parked, unless its profile has ended or
    /// been replaced since.
    pub(crate) fn resume(
        kctx: &KernelTurnCtx<'_>,
        parked: PortCallProfileSnapshot,
    ) -> Option<Self> {
        (Self::registered(kctx).as_ref() == Some(&parked.spec)).then_some(Self(parked))
    }

    /// Reports the signal: under `exclusive` and `runnable_procs` the caller
    /// goes `inactive` first and `active` last, and under `runnable_ports` the
    /// port goes `active` and `inactive` between. `pc` locates the caller's
    /// current function; without one its `Where` is 0.
    pub fn report(
        self,
        env: &InterpTurnEnv<'_, '_>,
        kctx: &mut KernelTurnCtx<'_>,
        pc: Option<usize>,
    ) {
        let PortCallProfileSnapshot { spec, port } = self.0;
        let (Some(atoms), receiver) = (env.atoms, spec.receiver) else {
            return;
        };
        let caller =
            (spec.runnable_procs && spec.exclusive && env.self_pid != receiver).then(|| {
                pc.and_then(|pc| env.module.function_containing_pc(pc as u32))
                    .map(|f| (env.module.name_atom, f.fun_atom, u32::from(f.arity)))
            });
        let ts = spec.timestamp;
        let mut sink = port_traces(kctx);
        let mut send = |who: RawWord, active: bool, mfa: Option<(u32, u32, u32)>| {
            sink.deliver(
                who,
                receiver,
                profile_message(atoms, ts, who, active, mfa),
                None,
            );
        };
        if let Some(mfa) = caller {
            send(env.self_pid, false, mfa);
        }
        if spec.runnable_ports {
            send(port, true, None);
            send(port, false, None);
        }
        if let Some(mfa) = caller {
            send(env.self_pid, true, mfa);
        }
    }
}

/// Whether a loaded erlang.beam exports `erlang:Fname/Arity`, so its own
/// wrapper runs.
pub(crate) fn erlang_beam_exports(env: &InterpTurnEnv<'_, '_>, fname: &str, arity: u8) -> bool {
    let (Some(cs), Some(atoms)) = (env.code_server, env.atoms) else {
        return false;
    };
    cs.resolve_export(atoms.intern("erlang"), atoms.intern(fname), arity)
        .is_some()
}

/// erlang.erl's `trace/3` and `trace_pattern/2,3` for a VM that has not loaded
/// erlang.beam: `ensure_tracer_module_loaded`, then the internal BIF, whose
/// errors name the `erlang` function and keep their cause, as
/// `error_with_inherited_info` re-raises them.
fn eval_native_trace_wrapper(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: &mut u32,
    fname: &str,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let flag = match (fname, arity) {
        ("trace", _) => Some(("tracer", env.regs[2])),
        (_, 3) => Some(("meta", env.regs[2])),
        _ => None,
    };
    if let Some((flag, flags_w)) = flag
        && let Some(outcome) = ensure_tracer_module_loaded(env, pc, reds, flag, flags_w)
    {
        return Err(outcome);
    }
    let (Some(atoms), reds_now) = (env.atoms, *reds) else {
        return Err(raise_beam_error(
            env,
            pc,
            *reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    env.raising_bif = Some((atoms.intern("erlang"), atoms.intern(fname), arity));
    let result = if fname == "trace" {
        eval_erlang_trace(env, kctx, pc, reds_now, None)
    } else {
        let flags_w = if arity == 3 {
            env.regs[2]
        } else {
            RawWord::nil()
        };
        let (mfa, ms) = (env.regs[0], env.regs[1]);
        if is_event_atom(env, mfa) {
            eval_event_pattern(env, kctx, pc, reds_now, None, mfa, ms, flags_w)
        } else {
            eval_trace_pattern(env, kctx.dir, pc, reds_now, None, [mfa, ms, flags_w])
        }
    };
    env.raising_bif = None;
    result
}

/// erlang.erl's `ensure_tracer_module_loaded(Flag, FlagList)`: a `{Flag,
/// Module, State}` tracer module that is not loaded is loaded by calling its
/// `enabled/3`, which raises `undef` when it cannot be. `Some` is the turn's
/// outcome: the autoload trap that runs the call again once the module is
/// loaded, or the `undef`.
fn ensure_tracer_module_loaded(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    flag: &str,
    flags_w: RawWord,
) -> Option<Result<usize, TurnOutcome>> {
    let (cs, atoms) = (env.code_server?, env.atoms?);
    let flag_atom = RawWord::atom(atoms.intern(flag));
    // `lists:keyfind(Flag, 1, FlagList)`: the first tuple keyed by `Flag`.
    let found = unpack_proper_list(env.heap, flags_w)?
        .into_iter()
        .find_map(|item| {
            env.heap
                .with_turn_read(item, |read, bw| {
                    let n = read.tuple_arity(bw)?;
                    let key = read.tuple_element_1based(bw, 1)?.raw();
                    (n >= 1 && key == flag_atom).then(|| {
                        (n == 3).then(|| {
                            (
                                read.tuple_element_1based(bw, 2).map(|e| e.raw()),
                                read.tuple_element_1based(bw, 3).map(|e| e.raw()),
                            )
                        })
                    })
                })
                .flatten()
        })?;
    let (Some(module_w), Some(state)) = found? else {
        return None;
    };
    let module = module_w.as_atom()?;
    // OTP preloads `erl_tracer`; here it is native and always available.
    if module == atoms.intern("erl_tracer") || cs.get_active(module).is_some() {
        return None;
    }
    let enabled = atoms.intern("enabled");
    if cs.has_autoload_candidate(module) {
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        *reds = 0;
        return Some(Err(TurnOutcome {
            kind: dreamvm_core_actor::TurnKind::Trap,
            payload: dreamvm_core_code::pack_autoload_trap_payload(module),
        }));
    }
    let args = [
        RawWord::atom(atoms.intern("trace_status")),
        env.self_pid,
        state,
    ];
    Some(raise_bif_error_with_frame(
        env,
        pc,
        *reds,
        RawWord::atom(ATOM_UNDEF),
        module,
        enabled,
        &args,
        None,
    ))
}

/// A traced call's argument as the tracer and the match spec see it. The
/// compiler's match-context reuse can leave a live match context in an
/// argument register; OTP publishes the bitstring of its unconsumed bits
/// (`copy_struct`'s `SUB_BITS_SUBTAG` arm, copy.c), and so does this.
fn published_arg(env: &mut InterpTurnEnv<'_, '_>, arg: RawWord) -> RawWord {
    let Some((orig, bit_off, bit_lim)) = crate::beam_ops::read_mctx_fields(env.heap, arg) else {
        return arg;
    };
    let bits = bit_lim.saturating_sub(bit_off) as usize;
    match env.heap.with_heap_mut(|h| {
        dreamvm_core_heap::binary::extract_otp_bitstring_raw(h, orig, bit_off as usize, bits)
    }) {
        Some((Ok(tail), ov)) => {
            if ov.is_none() {
                return tail;
            }
            env.saved_words.push(tail);
            crate::interp::gc_turn_roots(env, ov.as_ref(), 0);
            env.saved_words.pop().unwrap_or(tail)
        }
        _ => arg,
    }
}

/// No sequential trace message concerns a sensitive process
/// (`seq_trace_output_generic`, erl_trace.c).
fn seq_trace_hidden(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended.as_deref().is_some_and(|c| c.sensitive)
}

/// The trace events of a spawn (`erl_create_process`, erl_process.c). A parent
/// traced with `procs` reports `{trace, Parent, spawn, Child, Mfa}`, then `link`
/// for a linked spawn; a child that starts traced with `procs` reports
/// `{trace, Child, spawned, Parent, Mfa}`, then `getting_linked`. They reach the
/// tracers before anything the child does.
pub fn emit_spawn_traces(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    child: RawWord,
    (module, function, args): (u32, u32, RawWord),
    linked: bool,
    child_trace: &[dreamvm_core_actor::InheritedTracer],
) {
    let parent_traced = (*kctx.gates & gate_bits::TRACE_PROCS) != 0;
    let child_tracers: Vec<_> = child_trace
        .iter()
        .filter(|t| t.flags & actor_trace_flags::TF_PROCS != 0 && t.tracer != child)
        .copied()
        .collect();
    if !parent_traced && child_tracers.is_empty() {
        return;
    }
    let Some(atoms) = env.atoms else {
        return;
    };
    let mfa = [RawWord::atom(module), RawWord::atom(function), args];
    let mfa = alloc_tuple_gc(env, &mfa);
    let atom = |name| RawWord::atom(atoms.intern(name));
    let parent = env.self_pid;
    let mut traces = Vec::new();
    if parent_traced {
        for (session, flags, tracer) in own_tracers(env, actor_trace_flags::TF_PROCS) {
            let has_sched = (flags & actor_trace_flags::TF_SCHED_NO) != 0;
            let spawn = &[atom("spawn"), child, mfa];
            traces.push((
                session,
                parent,
                tracer,
                build_trace_detached_on_owner(env.heap, atoms, parent, flags, spawn),
                has_sched,
            ));
            if linked {
                let link = &[atom("link"), child];
                traces.push((
                    session,
                    parent,
                    tracer,
                    build_trace_detached_on_owner(env.heap, atoms, parent, flags, link),
                    has_sched,
                ));
            }
        }
    }
    for t in child_tracers {
        let has_sched = (t.flags & actor_trace_flags::TF_SCHED_NO) != 0;
        let spawned = &[atom("spawned"), parent, mfa];
        traces.push((
            t.session,
            child,
            t.tracer,
            build_trace_detached_on_owner(env.heap, atoms, child, t.flags, spawned),
            has_sched,
        ));
        if linked {
            let linked_ev = &[atom("getting_linked"), parent];
            traces.push((
                t.session,
                child,
                t.tracer,
                build_trace_detached_on_owner(env.heap, atoms, child, t.flags, linked_ev),
                has_sched,
            ));
        }
    }
    let dir = kctx.dir;
    let mut delivered_this_batch: Vec<RawWord> = Vec::new();
    let mut filtered = Vec::with_capacity(traces.len());
    for (session, from, tracer, payload, has_sched) in traces {
        let in_batch = delivered_this_batch
            .iter()
            .filter(|&&t| t == tracer)
            .count();
        let allowed = match session {
            None => true,
            Some(id) if tracer.as_pid().is_some() => {
                let qlen = dir.slot_for_pid(tracer).map_or(0, |s| {
                    let unread = s.msg_queue_len.load(core::sync::atomic::Ordering::Relaxed);
                    unread.saturating_add(s.pending_signal_len()) as usize
                });
                let pending_turn = kctx
                    .events
                    .iter()
                    .filter(|ev| {
                        matches!(
                            ev,
                            KernelTurnEvent::TraceDeliver { tracer: t, .. } if *t == tracer
                        )
                    })
                    .count();
                dir.trace_registry
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_admit_session_event(
                        Some(id),
                        qlen.saturating_add(pending_turn).saturating_add(in_batch),
                    )
            }
            Some(_) => true,
        };
        if allowed {
            delivered_this_batch.push(tracer);
            filtered.push((from, tracer, payload, has_sched));
        }
    }
    let mut sink = port_traces(kctx);
    for (from, tracer, payload, has_sched) in filtered {
        sink.deliver(from, tracer, payload, Some(has_sched));
    }
}

/// `monitor_busy_port` (`erl_trace.c`), called from `erts_suspend` once a busy
/// port has saved `pid` among its suspended senders: each session monitoring
/// `busy_port` receives `{monitor, Pid, busy_port, Port}`.
pub fn monitor_busy_port(kctx: &mut KernelTurnCtx<'_>, pid: RawWord, port: RawWord) {
    use dreamvm_core_actor::port_trace::{tuple_term, word};
    use dreamvm_core_actor::trace_registry::MONITOR_BUSY_PORT;
    if kctx.dir.monitor_flags.get() & MONITOR_BUSY_PORT == 0 {
        return;
    }
    let receivers = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .busy_receivers(false);
    // The dispatcher drops an event about the monitor itself (`sys_msg_dispatcher_func`).
    for receiver in receivers.into_iter().filter(|&r| r != pid) {
        let payload = tuple_term(&[
            word(RawWord::atom(dreamvm_core_word::static_atom("monitor"))),
            word(pid),
            word(RawWord::atom(dreamvm_core_word::static_atom("busy_port"))),
            word(port),
        ]);
        kctx.events.push(KernelTurnEvent::TraceDeliver {
            tracer: receiver,
            payload,
            has_scheduler_id: None,
        });
    }
}

/// Moves the GC trace events the process's collections recorded so far into
/// the turn's events, ahead of a trace event about to be queued, so its trace
/// messages leave in the order it generated them.
fn flush_gc_traces(env: &mut InterpTurnEnv<'_, '_>, events: &mut Vec<KernelTurnEvent>) {
    if let (Some(atoms), Some(cold)) = (env.atoms, env.cold_suspended.as_mut())
        && !cold.pending_gc_traces.is_empty()
    {
        for (tracer, payload, has_scheduler_id) in take_gc_traces(cold, atoms, env.self_pid) {
            events.push(KernelTurnEvent::TraceDeliver {
                tracer,
                payload,
                has_scheduler_id: Some(has_scheduler_id),
            });
        }
    }
}

/// Runs `gc_fn(env)`, an explicit collection, and queues the GC trace events it
/// recorded with this turn's other events.
pub fn run_gc_with_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    gc_fn: impl FnOnce(&mut InterpTurnEnv<'_, '_>),
) {
    gc_fn(env);
    if let Some(kc) = kctx {
        flush_gc_traces(env, kc.events);
    }
}

/// The `(flags, tracer)` of each session tracing this process's collections.
pub(crate) fn gc_tracers(env: &InterpTurnEnv<'_, '_>) -> Vec<(u32, RawWord)> {
    own_tracers(env, actor_trace_flags::TF_GARBAGE_COLLECTION)
        .into_iter()
        .map(|(_, flags, tracer)| (flags, tracer))
        .collect()
}

/// Records a `gc_*` trace event for each of `tracers`. Its `Info` is
/// `[{wordsize, WordSize} | process_info(Pid, garbage_collection_info)]`, as
/// `trace_gc` (erl_trace.c) builds it; `word_size` is the words the collection
/// was asked to make room for at a start, and the words it freed at an end.
pub(crate) fn record_gc_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    stack_words: usize,
    tracers: &[(u32, RawWord)],
    tag: &str,
    word_size: usize,
) {
    let values = crate::emulator_log::gc_info_values(env.heap, stack_words);
    record_gc_trace_info(env, tracers, tag, word_size, values);
}

/// Records `tag` with `values` as its `garbage_collection_info`. A
/// `gc_max_heap_size` event carries no word size (`reached_max_heap_size`).
pub(crate) fn record_gc_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    tracers: &[(u32, RawWord)],
    tag: &str,
    word_size: usize,
    values: [usize; 11],
) {
    let Some(atoms) = env.atoms else {
        return;
    };
    let mut info = [0u64; 12];
    info[0] = word_size as u64;
    for (slot, value) in info[1..].iter_mut().zip(values) {
        *slot = value as u64;
    }
    let tag = atoms.intern(tag);
    let cold = ensure_cold_state(env.cold_suspended);
    for &(trace_flags, tracer) in tracers {
        cold.pending_gc_traces
            .push(dreamvm_core_actor::PendingGcTrace {
                tracer,
                tag,
                info,
                scheduler: scheduler_of(trace_flags, env.self_pid),
                stamp: take_trace_stamp(trace_flags),
            });
    }
}

/// Builds the GC trace messages `cold` has recorded, emptying its queue.
pub fn take_gc_traces(
    cold: &mut dreamvm_core_actor::ColdSuspendedState,
    atoms: &AtomTable,
    tracee: RawWord,
) -> Vec<(RawWord, DetachedTerm, bool)> {
    if cold.pending_gc_traces.is_empty() {
        return Vec::new();
    }
    let mut scratch = RegionOwner::with_capacity(64, 0);
    let mut out = Vec::with_capacity(cold.pending_gc_traces.len());
    let pending = cold.pending_gc_traces.to_vec();
    cold.pending_gc_traces.clear();
    let max_heap_tag = atoms.intern("gc_max_heap_size");
    for ev in pending {
        let keys = core::iter::once("wordsize").chain(crate::emulator_log::GC_INFO_KEYS);
        let skip = usize::from(ev.tag == max_heap_tag);
        let pairs: Vec<(u32, u64)> = keys
            .map(|k| atoms.intern(k))
            .zip(ev.info)
            .skip(skip)
            .collect();
        scratch.reserve_young(pairs.len() * 7);
        let mut list = RawWord::nil();
        for &(key, value) in pairs.iter().rev() {
            let val_w = if let Ok(signed) = i64::try_from(value)
                && let Some(sm) = RawWord::try_from_i64(signed)
            {
                sm
            } else {
                scratch
                    .with_heap_mut(|h| dreamvm_core_heap::bigint::from_u64(h, value))
                    .map_or(RawWord::small(0), |(w, _)| w)
            };
            let top = scratch.young_top;
            scratch.young[top] = RawWord::tuple_header(2);
            scratch.young[top + 1] = RawWord::atom(key);
            scratch.young[top + 2] = val_w;
            scratch.young[top + 3] = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
            scratch.young[top + 4] = list;
            scratch.young_top = top + 5;
            list = RawWord::direct(TAG_CONS, SPACE_YOUNG, top + 3);
        }
        let payload = build_stamped_trace(
            &mut scratch,
            atoms,
            tracee,
            ev.stamp,
            ev.scheduler,
            &[RawWord::atom(ev.tag), list],
        );
        out.push((ev.tracer, payload, ev.scheduler.is_some()));
    }
    out
}

/// Whether a call must look for breakpoints: the process is call traced, or
/// some function has a breakpoint every process hits. This is all an untraced
/// call pays.
#[inline(always)]
pub fn breakpoints_armed(env: &InterpTurnEnv<'_, '_>, kctx: Option<&KernelTurnCtx<'_>>) -> bool {
    kctx.is_some_and(|kc| (*kc.gates & gate_bits::TRACE_CALLS) != 0)
        || env
            .code_server
            .is_some_and(|cs| cs.has_every_process_breakpoints())
}

/// Monotonic nanoseconds, the clock `call_time` charges with (`get_mtime`).
fn profile_clock_ns() -> u64 {
    dreamvm_core_heap::clock::monotonic_elapsed_duration().as_nanos() as u64
}

/// What a call does once its function's breakpoints have acted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum CallBreak {
    /// Enter the function.
    Run,
    /// `erts_debug:breakpoint/2` marked the function: call the process's
    /// `error_handler:breakpoint/3` instead (`op_i_debug_breakpoint`).
    Reroute,
}

/// `{caller}` of a traced call: the function that made it. A BIF runs without a
/// call frame of its own, so a non-tail BIF call (`bif_call_pc`) is made by the
/// function holding that instruction; any other call returns to its caller
/// through the top frame.
fn traced_call_caller(
    env: &InterpTurnEnv<'_, '_>,
    bif_call_pc: Option<usize>,
) -> Option<(u32, u32, u32)> {
    if let Some(pc) = bif_call_pc {
        let f = env.module.function_containing_pc(pc as u32)?;
        return Some((env.module.name_atom, f.fun_atom, u32::from(f.arity)));
    }
    let frame = env.call_frames.last()?;
    let module = env.code_server?.get_by_id(frame.caller_mod_id)?;
    let f = module.function_containing_pc(frame.ret_pc)?;
    Some((module.name_atom, f.fun_atom, u32::from(f.arity)))
}

/// Hits every session's breakpoint on the entered function `mfa`, as
/// `do_session_breakpoint` (beam_bp.c) does for each `GenericBp`: the call
/// trace and the `call_time` and `call_memory` profiles of a session that call
/// traces the process, then any `meta` trace and `call_count`, which act for
/// every process. A `global` call trace applies to external calls only. Only
/// after every session has acted does a debug mark reroute the call, as
/// `erts_generic_breakpoint` checks `ERTS_BPF_DEBUG` last.
#[cold]
#[inline(never)]
pub fn on_call_breakpoints(
    env: &mut InterpTurnEnv<'_, '_>,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
    mfa: (u32, u32, u8),
    is_external_call: bool,
    call_depth_for_return: u32,
    bif_call_pc: Option<usize>,
) -> CallBreak {
    let Some(cs) = env.code_server else {
        return CallBreak::Run;
    };
    // A sensitive process passes every breakpoint untouched, counts and debug
    // marks included (`erts_generic_breakpoint`, beam_bp.c).
    if env.cold_suspended.as_deref().is_some_and(|c| c.sensitive) {
        return CallBreak::Run;
    }
    let breakpoints = cs.breakpoints_of(mfa.0, mfa.1, mfa.2);
    if breakpoints.is_empty() {
        return CallBreak::Run;
    }
    let caller = traced_call_caller(env, bif_call_pc);
    let mut reroute = false;
    let traced = kctx
        .as_deref()
        .is_some_and(|kc| (*kc.gates & gate_bits::TRACE_CALLS) != 0);
    for bp in breakpoints {
        reroute |= bp.debug;
        let entry = if traced {
            env.cold_suspended
                .as_deref()
                .and_then(|c| session_entry(c, bp.session))
                .filter(|&(flags, _)| (flags & actor_trace_flags::TF_CALL) != 0)
        } else {
            None
        };
        // A silent session still runs its spec, which may clear `silent`;
        // `trace_call_for_session` then holds the message back (`erts_call_trace`).
        if let (Some((flags, tracer)), Some(kc)) = (entry, kctx.as_deref_mut())
            && tracer != env.self_pid
        {
            let call = match (&bp.local, &bp.global) {
                (Some(spec), _) => Some((spec, true)),
                (None, Some(spec)) if is_external_call => Some((spec, false)),
                _ => None,
            };
            if let Some((spec, local)) = call {
                trace_call_for_session(
                    env,
                    kc,
                    CallTracer::Process {
                        session: bp.session,
                        flags,
                        tracer,
                        local,
                    },
                    spec,
                    mfa,
                    (call_depth_for_return, caller),
                );
            }
        }
        if let (Some(meta), Some(kc)) = (&bp.meta, kctx.as_deref_mut()) {
            meta_call(
                env,
                kc,
                bp.session,
                meta,
                mfa,
                (call_depth_for_return, caller),
            );
        }
        if let Some(count) = &bp.call_count {
            count.hit();
        }
        if entry.is_some() {
            profile_call(env, &bp, mfa, call_depth_for_return);
        }
    }
    if reroute {
        CallBreak::Reroute
    } else {
        CallBreak::Run
    }
}

/// A `meta` trace's call event (`erts_call_trace` without a tracer ref): the
/// meta tracer takes it with the fixed flags `call` and `timestamp`, whatever
/// the process's own; a tracer that has gone is removed, and the process's own
/// events are discarded (`erl_tracer:enabled/3`).
fn meta_call(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    session: Option<i64>,
    meta: &dreamvm_core_code::breakpoints::MetaTrace,
    mfa: (u32, u32, u8),
    site: (u32, Option<(u32, u32, u32)>),
) {
    let Some(tracer) = meta.tracer() else {
        return;
    };
    if dreamvm_core_actor::trace_registry::is_module_tracer(tracer) {
        // A tracer module answers `enabled/3` itself (`erts_call_trace`).
        let entry = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .module_tracer(tracer)
            .cloned();
        let (Some(entry), Some(cs), Some(atoms)) = (entry, env.code_server, env.atoms) else {
            return;
        };
        use crate::tracer_module::{Family, Verdict, enabled};
        match enabled(
            cs,
            atoms,
            &entry,
            Family::Call,
            "trace_status",
            env.self_pid,
        ) {
            Verdict::Remove => {
                meta.remove_tracer();
                return;
            }
            _ if enabled(cs, atoms, &entry, Family::Call, "call", env.self_pid)
                != Verdict::Trace =>
            {
                return;
            }
            _ => {}
        }
    } else if !kctx.dir.is_alive_or_open(tracer) {
        meta.remove_tracer();
        return;
    } else if tracer == env.self_pid {
        return;
    }
    trace_call_for_session(
        env,
        kctx,
        CallTracer::Meta { session, tracer },
        &meta.spec,
        mfa,
        site,
    );
}

/// `call_time` and `call_memory` on entering `mfa` (`erts_trace_call_acc`): the
/// time or allocation since the last switch goes to the function the process
/// was in, this function's call is counted, and the process is now in it. Unless
/// the function was tail called from one already accounted, its return charges
/// it and resumes the function it left.
fn profile_call(
    env: &mut InterpTurnEnv<'_, '_>,
    bp: &dreamvm_core_code::breakpoints::SessionBreakpoint,
    mfa: (u32, u32, u8),
    call_depth_for_return: u32,
) {
    // Admitting a call counts it, atomically with the profile being active.
    let pid = env.self_pid;
    let time = bp.call_time.as_ref().filter(|p| p.admit_call(pid));
    let memory = bp.call_memory.as_ref().filter(|p| p.admit_call(pid));
    if time.is_none() && memory.is_none() {
        return;
    }
    let allocated = if memory.is_some() {
        env.heap.allocated_words()
    } else {
        0
    };
    let cs = env.code_server;
    let cold = ensure_cold_state(env.cold_suspended);
    let mut resume = None;
    if time.is_some() {
        resume = charge_and_enter(
            &mut cold.call_time_cursors,
            bp.session,
            mfa,
            profile_clock_ns(),
            |prev, delta| {
                if let Some(p) = profile_of(cs, bp.session, prev, false) {
                    p.accumulate(pid, 0, delta);
                }
            },
        );
    }
    if memory.is_some() {
        resume = charge_and_enter(
            &mut cold.call_memory_cursors,
            bp.session,
            mfa,
            allocated,
            |prev, delta| {
                if let Some(p) = profile_of(cs, bp.session, prev, true) {
                    p.accumulate(pid, 0, delta);
                }
            },
        );
    }
    // A return trace or accounting frame already on top takes this function's
    // return, as when it was tail called (`do_session_breakpoint`).
    let framed = cold
        .return_trace_frames
        .last()
        .is_some_and(|h| h.call_depth == call_depth_for_return);
    if !framed {
        cold.return_trace_frames.push(ReturnTraceHook {
            session: bp.session,
            call_depth: call_depth_for_return,
            action: ReturnHookAction::Profile {
                time: time.is_some(),
                memory: memory.is_some(),
                resume,
            },
        });
    }
}

/// Moves `session`'s cursor in `cursors` to `mfa` at `now`, handing what the
/// function it left used since its mark to `charge`; returns that function.
fn charge_and_enter(
    cursors: &mut Vec<
        dreamvm_core_actor::ProfileCursor,
        dreamvm_core_heap::OriginAlloc<dreamvm_core_heap::Processes>,
    >,
    session: Option<i64>,
    mfa: (u32, u32, u8),
    now: u64,
    charge: impl FnOnce((u32, u32, u8), u64),
) -> Option<(u32, u32, u8)> {
    let Some(cursor) = cursors.iter_mut().find(|c| c.session == session) else {
        cursors.push(dreamvm_core_actor::ProfileCursor {
            session,
            current: Some(mfa),
            mark: now,
        });
        return None;
    };
    let prev = cursor.current.replace(mfa);
    if let Some(prev) = prev {
        charge(prev, now.saturating_sub(cursor.mark));
    }
    cursor.mark = now;
    prev
}

/// `session`'s `call_time` (or with `memory`, `call_memory`) profile on `mfa`,
/// paused or not (`get_time_break`, `get_memory_break`).
fn profile_of(
    cs: Option<&dreamvm_core_code::CodeServer>,
    session: Option<i64>,
    mfa: (u32, u32, u8),
    memory: bool,
) -> Option<Arc<dreamvm_core_code::breakpoints::CallProfile>> {
    let bp = cs?
        .session_breakpoint(session, mfa.0, mfa.1, mfa.2)
        .flatten()?;
    if memory {
        bp.call_memory.clone()
    } else {
        bp.call_time.clone()
    }
}

/// A returning function's profile frame (`erts_call_trace_return`): it is
/// charged what it used since the last switch, and `resume` is current again.
fn profile_return(
    env: &mut InterpTurnEnv<'_, '_>,
    session: Option<i64>,
    (time, memory): (bool, bool),
    resume: Option<(u32, u32, u8)>,
) {
    let allocated = if memory {
        env.heap.allocated_words()
    } else {
        0
    };
    let (pid, cs) = (env.self_pid, env.code_server);
    let Some(cold) = env.cold_suspended.as_deref_mut() else {
        return;
    };
    if session_entry(cold, session).is_none() {
        return;
    }
    for (on, cursors, now, is_memory) in [
        (time, &mut cold.call_time_cursors, profile_clock_ns(), false),
        (memory, &mut cold.call_memory_cursors, allocated, true),
    ] {
        if !on {
            continue;
        }
        let Some(cursor) = cursors.iter_mut().find(|c| c.session == session) else {
            continue;
        };
        if let Some(current) = cursor.current
            && let Some(p) = profile_of(cs, session, current, is_memory)
        {
            p.accumulate(pid, 0, now.saturating_sub(cursor.mark));
        }
        cursor.current = resume;
        cursor.mark = now;
    }
}

/// The process leaves (`out`) or enters (`in`) a scheduler while call traced
/// (`erts_schedule_time_break`): leaving charges each session's current
/// `call_time` function, entering restarts the clock.
pub fn schedule_time_break(
    cold: &mut dreamvm_core_actor::ColdSuspendedState,
    cs: &dreamvm_core_code::CodeServer,
    pid: RawWord,
    scheduled_in: bool,
) {
    if cold.call_time_cursors.is_empty() {
        return;
    }
    let now = profile_clock_ns();
    for cursor in cold.call_time_cursors.iter_mut() {
        if !scheduled_in
            && let Some(current) = cursor.current
            && let Some(p) = profile_of(Some(cs), cursor.session, current, false)
        {
            p.accumulate(pid, 0, now.saturating_sub(cursor.mark));
        }
        cursor.mark = now;
    }
}

/// Settles elapsed `call_time` and `call_memory` onto the outgoing `BeamHome` MFAs and
/// parks their active cursor identities so child `apply` frames never double-charge time
/// or heap allocations to the parent MFA.
pub fn settle_and_park_profile_on_enter_native(
    cold: &mut dreamvm_core_actor::ColdSuspendedState,
    heap: &mut dreamvm_core_heap::RegionOwner,
    cs: &dreamvm_core_code::CodeServer,
    pid: RawWord,
) -> Vec<
    dreamvm_core_actor::SavedProfileCurrent,
    dreamvm_core_heap::OriginAlloc<dreamvm_core_heap::Processes>,
> {
    let mut saved = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
    if cold.call_time_cursors.is_empty() && cold.call_memory_cursors.is_empty() {
        return saved;
    }
    let now = profile_clock_ns();
    for cursor in cold.call_time_cursors.iter_mut() {
        if let Some(current) = cursor.current.take() {
            if let Some(p) = profile_of(Some(cs), cursor.session, current, false) {
                p.accumulate(pid, 0, now.saturating_sub(cursor.mark));
            }
            saved.push((cursor.session, Some(current), None));
        }
        cursor.mark = now;
    }
    let alloc = heap.allocated_words();
    for cursor in cold.call_memory_cursors.iter_mut() {
        if let Some(current) = cursor.current.take() {
            if let Some(p) = profile_of(Some(cs), cursor.session, current, true) {
                p.accumulate(pid, 0, alloc.saturating_sub(cursor.mark));
            }
            if let Some(entry) = saved.iter_mut().find(|e| e.0 == cursor.session) {
                entry.2 = Some(current);
            } else {
                saved.push((cursor.session, None, Some(current)));
            }
        }
        cursor.mark = alloc;
    }
    saved
}

/// Restores the outer `BeamHome`'s active `call_time` / `call_memory` cursor identities
/// and rebases their marks to the current clock and heap allocation counter.
pub fn restore_and_rebase_profile_on_exit_native(
    cold: &mut dreamvm_core_actor::ColdSuspendedState,
    heap: &mut dreamvm_core_heap::RegionOwner,
    saved: &[dreamvm_core_actor::SavedProfileCurrent],
) {
    if saved.is_empty() && cold.call_time_cursors.is_empty() && cold.call_memory_cursors.is_empty()
    {
        return;
    }
    let now = profile_clock_ns();
    let alloc = heap.allocated_words();
    for cursor in cold.call_time_cursors.iter_mut() {
        cursor.mark = now;
    }
    for cursor in cold.call_memory_cursors.iter_mut() {
        cursor.mark = alloc;
    }
    for &(session, time_cur, mem_cur) in saved {
        if let Some(tc) = time_cur
            && let Some(cursor) = cold
                .call_time_cursors
                .iter_mut()
                .find(|c| c.session == session)
        {
            cursor.current = Some(tc);
            cursor.mark = now;
        }
        if let Some(mc) = mem_cur
            && let Some(cursor) = cold
                .call_memory_cursors
                .iter_mut()
                .find(|c| c.session == session)
        {
            cursor.current = Some(mc);
            cursor.mark = alloc;
        }
    }
}

/// Who takes a call event: the process's tracer in a session that call traces
/// it, with its flags, or a meta trace's own tracer.
#[derive(Clone, Copy)]
enum CallTracer {
    Process {
        session: Option<i64>,
        flags: u32,
        tracer: RawWord,
        /// A `local` pattern rather than a `global` one.
        local: bool,
    },
    Meta {
        session: Option<i64>,
        tracer: RawWord,
    },
}

/// The fixed flags of a meta trace's events (`erts_call_trace`).
const META_TRACE_FLAGS: u32 = actor_trace_flags::TF_CALL | actor_trace_flags::TF_TS_NOW;

/// One `call` event for a call of `mfa` matching `spec`, and its return hook.
fn trace_call_for_session(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    to: CallTracer,
    spec: &dreamvm_core_code::breakpoints::TraceMatch,
    (mod_atom, fun_atom, arity): (u32, u32, u8),
    (call_depth_for_return, caller): (u32, Option<(u32, u32, u32)>),
) {
    let Some(atoms) = env.atoms else {
        return;
    };
    let (session, trace_flags, tracer_pid, local_pattern, meta_tracer) = match to {
        CallTracer::Process {
            session,
            flags,
            tracer,
            local,
        } => (session, flags, tracer, local, None),
        CallTracer::Meta { session, tracer } => {
            (session, META_TRACE_FLAGS, tracer, true, Some(tracer))
        }
    };
    let spec = &spec.compiled;
    let arity_u = (arity as usize).min(env.regs.len());
    let saved_mark = env.saved_words.len();
    let mut args_list = RawWord::nil();
    for i in (0..arity_u).rev() {
        env.saved_words.push(args_list);
        let arg_w = published_arg(env, env.regs[i]);
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        args_list = alloc_cons_gc(env, arg_w, prev);
    }
    env.saved_words.push(args_list);

    let process_dump = spec.uses_process_dump().then(|| {
        crate::backtrace::render_backtrace(
            &crate::backtrace::StackView {
                module: env.module,
                pc: *env.pc,
                call_frames: &env.call_frames[..],
                saved_words: &env.saved_words[..saved_mark],
            },
            env.code_server,
            env.heap,
            atoms,
        )
        .into_bytes()
    });
    let host = EventTraceHost {
        process: trace_process(env.self_pid, kctx.dir.local_node_atom(), atoms),
        caller,
        process_dump: process_dump.as_deref(),
        session,
        atoms,
        dir: kctx.dir,
        state: core::cell::RefCell::new(EventTraceState {
            gates: &mut *kctx.gates,
            cold: ensure_cold_state(env.cold_suspended),
            others: Vec::new(),
        }),
    };
    let outcome = env
        .heap
        .with_heap_mut(|h| spec.evaluate(args_list, h, Some(atoms), &host));
    kctx.events.extend(host.state.into_inner().others);
    let Some((matched_out, ov)) = outcome else {
        env.saved_words.truncate(saved_mark);
        return;
    };
    // `erts_call_trace`: the spec may have removed or silenced this session's entry;
    // the event keeps the tracer it had before the spec ran. A meta trace is never
    // silent.
    let trace_flags = if meta_tracer.is_some() {
        trace_flags
    } else {
        let now = env
            .cold_suspended
            .as_deref()
            .and_then(|c| session_entry(c, session))
            .map_or(0, |(flags, _)| flags);
        if (now & actor_trace_flags::TF_SILENT) != 0 {
            env.saved_words.truncate(saved_mark);
            return;
        }
        now
    };
    let mut msg_extra = matched_out.message;
    if let Some(ov_ref) = ov {
        if let Some(mw) = msg_extra {
            env.saved_words.push(mw);
        }
        gc_turn_roots(env, Some(&ov_ref), 8);
        if msg_extra.is_some() {
            msg_extra = env.saved_words.pop();
        }
    }
    let args_list_reloc = env.saved_words.pop().unwrap_or(RawWord::nil());
    debug_assert_eq!(env.saved_words.len(), saved_mark);

    if !matched_out.matched {
        return;
    }

    if !matched_out.suppress_call {
        if let Some(mw) = msg_extra {
            env.saved_words.push(mw);
        }
        let args_or_arity = if (trace_flags & actor_trace_flags::TF_ARITY) != 0 {
            RawWord::small(i64::from(arity))
        } else {
            args_list_reloc
        };
        let mfa_tup = alloc_tuple_gc(
            env,
            &[
                RawWord::atom(mod_atom),
                RawWord::atom(fun_atom),
                args_or_arity,
            ],
        );
        let msg_reloc = if msg_extra.is_some() {
            env.saved_words.pop()
        } else {
            None
        };
        let call_atom = RawWord::atom(atoms.intern("call"));
        if admit_trace_deliver(kctx.dir, kctx.events, session, tracer_pid) {
            let det = if let Some(extra_w) = msg_reloc {
                build_trace_detached_on_owner(
                    env.heap,
                    atoms,
                    env.self_pid,
                    trace_flags,
                    &[call_atom, mfa_tup, extra_w],
                )
            } else {
                build_trace_detached_on_owner(
                    env.heap,
                    atoms,
                    env.self_pid,
                    trace_flags,
                    &[call_atom, mfa_tup],
                )
            };
            flush_gc_traces(env, kctx.events);
            kctx.events.push(KernelTurnEvent::TraceDeliver {
                tracer: tracer_pid,
                payload: det,
                has_scheduler_id: Some((trace_flags & actor_trace_flags::TF_SCHED_NO) != 0),
            });
        }
    }

    // `erts_call_trace`: `return_to` applies to `local` patterns of a process traced
    // with the `return_to` flag; no process flag affects a meta trace. At most one
    // `return_to` hook is armed per `(session, call_depth_for_return)` continuation,
    // matching OTP's `!IsReturnToTrace(*c_p->stop)` check across tail-call chains.
    let return_to = meta_tracer.is_none()
        && local_pattern
        && (trace_flags & actor_trace_flags::TF_RETURN_TO) != 0;
    let already_return_to = return_to
        && env.cold_suspended.as_ref().is_some_and(|c| {
            c.return_trace_frames
                .iter()
                .rev()
                .take_while(|h| h.call_depth >= call_depth_for_return)
                .any(|h| {
                    h.call_depth == call_depth_for_return
                        && h.session == session
                        && matches!(h.action, ReturnHookAction::Trace(ref t) if t.return_to)
                })
        });
    let arm_return_to = return_to && !already_return_to;
    if matched_out.return_trace || arm_return_to {
        ensure_cold_state(env.cold_suspended)
            .return_trace_frames
            .push(ReturnTraceHook {
                session,
                call_depth: call_depth_for_return,
                action: ReturnHookAction::Trace(ReturnTrace {
                    mod_atom,
                    fun_atom,
                    arity,
                    exception_trace: matched_out.exception_trace,
                    return_from: matched_out.return_trace,
                    return_to: arm_return_to,
                    meta_tracer,
                }),
            });
    }
}

/// Fires any pending `{return_trace}` hooks armed at `>= current_call_depth`, returning the
/// potentially GC-relocated `ret_val`.
#[cold]
#[inline(never)]
pub fn on_return_traced(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    current_call_depth: u32,
    mut ret_val: RawWord,
    return_site: Option<(u32, u32)>,
) -> RawWord {
    let Some(atoms) = env.atoms else {
        return ret_val;
    };
    loop {
        let popped = env.cold_suspended.as_mut().and_then(|c| {
            let last = c.return_trace_frames.last()?;
            if last.call_depth >= current_call_depth {
                let hook = c.return_trace_frames.pop()?;
                let entry = session_entry(c, hook.session);
                Some((hook, entry))
            } else {
                None
            }
        });
        let Some((hook, entry)) = popped else {
            break;
        };
        let trace = match hook.action {
            ReturnHookAction::Trace(trace) => trace,
            ReturnHookAction::Profile {
                time,
                memory,
                resume,
            } => {
                profile_return(env, hook.session, (time, memory), resume);
                continue;
            }
        };
        let hook_session = hook.session;
        let Some((trace_flags, tracer_pid)) = return_tracer(env, &trace, entry) else {
            continue;
        };
        env.saved_words.push(ret_val);
        let hook = trace;
        if hook.return_from && admit_trace_deliver(kctx.dir, kctx.events, hook_session, tracer_pid)
        {
            let mfa_tup = alloc_tuple_gc(
                env,
                &[
                    RawWord::atom(hook.mod_atom),
                    RawWord::atom(hook.fun_atom),
                    RawWord::small(hook.arity as i64),
                ],
            );
            let ret_now = *env.saved_words.last().unwrap_or(&ret_val);
            let ret_from_atom = RawWord::atom(atoms.intern("return_from"));
            let det = build_trace_detached_on_owner(
                env.heap,
                atoms,
                env.self_pid,
                trace_flags,
                &[ret_from_atom, mfa_tup, ret_now],
            );
            flush_gc_traces(env, kctx.events);
            kctx.events.push(KernelTurnEvent::TraceDeliver {
                tracer: tracer_pid,
                payload: det,
                has_scheduler_id: Some((trace_flags & actor_trace_flags::TF_SCHED_NO) != 0),
            });
        }
        if hook.return_to && admit_trace_deliver(kctx.dir, kctx.events, hook_session, tracer_pid) {
            // `erts_trace_return_to`: the function holding the return address.
            let caller = return_site.and_then(|(mod_id, ret_pc)| {
                let module = env.code_server.and_then(|cs| cs.get_by_id(mod_id))?;
                let f = module.function_containing_pc(ret_pc)?;
                Some((module.name_atom, f.fun_atom, f.arity))
            });
            let where_w = match caller {
                Some((m, f, a)) => alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(m),
                        RawWord::atom(f),
                        RawWord::small(i64::from(a)),
                    ],
                ),
                None => RawWord::atom(ATOM_UNDEFINED),
            };
            let det = build_trace_detached_on_owner(
                env.heap,
                atoms,
                env.self_pid,
                trace_flags,
                &[RawWord::atom(atoms.intern("return_to")), where_w],
            );
            flush_gc_traces(env, kctx.events);
            kctx.events.push(KernelTurnEvent::TraceDeliver {
                tracer: tracer_pid,
                payload: det,
                has_scheduler_id: Some((trace_flags & actor_trace_flags::TF_SCHED_NO) != 0),
            });
        }
        ret_val = env.saved_words.pop().unwrap_or(ret_val);
    }
    ret_val
}

/// Who takes a returning function's trace events, with which flags
/// (`erts_trace_return`): a meta trace's tracer with the fixed meta flags, else
/// the session's tracer of a process the session still call traces.
fn return_tracer(
    env: &InterpTurnEnv<'_, '_>,
    trace: &ReturnTrace,
    entry: Option<(u32, RawWord)>,
) -> Option<(u32, RawWord)> {
    let (flags, tracer) = match trace.meta_tracer {
        Some(tracer) => (META_TRACE_FLAGS, tracer),
        None => entry.filter(|&(flags, _)| (flags & actor_trace_flags::TF_CALL) != 0)?,
    };
    (tracer != env.self_pid).then_some((flags, tracer))
}

#[inline(always)]
pub fn has_pending_return_trace(env: &InterpTurnEnv<'_, '_>, min_depth: u32) -> bool {
    env.cold_suspended.as_ref().is_some_and(|c| {
        c.return_trace_frames
            .last()
            .is_some_and(|h| h.call_depth >= min_depth)
    })
}

/// Unwinds pending `ReturnTraceHook`s down to the active catch target (or `0` if uncaught),
/// emitting `{trace[_ts], Pid, exception_from, {M, F, Arity}, {Class, Reason}}` for hooks
/// armed with `{exception_trace}`.
pub fn unwind_exception_traces(
    env: &mut InterpTurnEnv<'_, '_>,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
    class_atom: u32,
    mut reason: RawWord,
) -> RawWord {
    let target_depth = env.catch_frames.last().map(|cf| cf.call_depth);
    let has_any = env.cold_suspended.as_ref().is_some_and(|c| {
        c.return_trace_frames
            .last()
            .is_some_and(|h| target_depth.is_none_or(|d| h.call_depth > d))
    });
    if !has_any {
        return reason;
    }

    loop {
        let popped = env.cold_suspended.as_mut().and_then(|c| {
            let last = c.return_trace_frames.last()?;
            if target_depth.is_none_or(|d| last.call_depth > d) {
                let hook = c.return_trace_frames.pop()?;
                let entry = session_entry(c, hook.session);
                Some((hook, entry))
            } else {
                None
            }
        });
        let Some((hook, entry)) = popped else {
            break;
        };
        let hook_session = hook.session;
        let hook = match hook.action {
            ReturnHookAction::Profile {
                time,
                memory,
                resume,
            } => {
                profile_return(env, hook_session, (time, memory), resume);
                continue;
            }
            ReturnHookAction::Trace(hook) => hook,
        };
        let (Some(kc), Some(atoms)) = (kctx.as_deref_mut(), env.atoms) else {
            continue;
        };
        if !hook.exception_trace {
            continue;
        }
        let Some((trace_flags, tracer_pid)) = return_tracer(env, &hook, entry) else {
            continue;
        };
        if !admit_trace_deliver(kc.dir, kc.events, hook_session, tracer_pid) {
            continue;
        }
        env.saved_words.push(reason);
        let mfa_tup = alloc_tuple_gc(
            env,
            &[
                RawWord::atom(hook.mod_atom),
                RawWord::atom(hook.fun_atom),
                RawWord::small(hook.arity as i64),
            ],
        );
        env.saved_words.push(mfa_tup);
        let r_cur = env.saved_words[env.saved_words.len() - 2];
        let exc_pair = alloc_tuple_gc(env, &[RawWord::atom(class_atom), r_cur]);
        let mfa_reloc = env.saved_words.pop().unwrap_or(mfa_tup);
        reason = env.saved_words.pop().unwrap_or(reason);

        let exc_from_atom = RawWord::atom(atoms.intern("exception_from"));
        let det = build_trace_detached_on_owner(
            env.heap,
            atoms,
            env.self_pid,
            trace_flags,
            &[exc_from_atom, mfa_reloc, exc_pair],
        );
        flush_gc_traces(env, kc.events);
        kc.events.push(KernelTurnEvent::TraceDeliver {
            tracer: tracer_pid,
            payload: det,
            has_scheduler_id: Some((trace_flags & actor_trace_flags::TF_SCHED_NO) != 0),
        });
    }
    reason
}

/// Syncs `cold.seq_reset_epoch` against `dir.seq_reset_epoch()`, clearing process counters
/// and active `seq_token` if `erlang:system_flag(reset_seq_trace, true)` ran since last turn.
fn sync_actor_seq_epoch(
    cold_opt: &mut Option<
        Box<
            dreamvm_core_actor::ColdSuspendedState,
            dreamvm_core_heap::OriginAlloc<dreamvm_core_heap::Processes>,
        >,
    >,
    gates: &mut u32,
    dir: &dreamvm_core_actor::PidSlotDirectory,
) -> u64 {
    let cur_ep = dir.seq_reset_epoch();
    if let Some(cold) = cold_opt.as_mut()
        && cold.seq_reset_epoch < cur_ep
    {
        cold.seq_reset_epoch = cur_ep;
        cold.seq_trace_clock = 0;
        cold.seq_trace_lastcnt = 0;
        cold.seq_token = None;
        if cold.causal_token.is_none() {
            *gates &= !gate_bits::SEQ_CAUSAL;
        }
    }
    cur_ep
}

/// The caller's `{Flags, Label, Serial, From, LastCnt}` sequential trace token, or
/// `[]` without one (`process_info(self(), sequential_trace_token)`).
pub(crate) fn own_seq_token_word(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
) -> RawWord {
    sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    match env.cold_suspended.as_ref().and_then(|c| c.seq_token) {
        None => RawWord::nil(),
        Some(t) => alloc_tuple_gc(
            env,
            &[
                RawWord::small(t.flags as i64),
                t.label,
                seq_counter_word(t.serial),
                t.sender,
                seq_counter_word(t.lastcnt),
            ],
        ),
    }
}

/// `{seq_trace, Label, {Kind, {LastCnt, Serial}, From, To, Msg}}`, with a
/// fourth timestamp element when `token_flags` ask for one (`erl_tracer`).
#[allow(clippy::too_many_arguments)]
fn build_seq_trace_event_detached(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    token_flags: u8,
    label_w: RawWord,
    kind_name: &str,
    lastcnt: u64,
    serial: u64,
    sender: RawWord,
    receiver: RawWord,
    msg_w: RawWord,
) -> DetachedTerm {
    let seq_trace_atom = RawWord::atom(atoms.intern("seq_trace"));
    let kind_atom = RawWord::atom(atoms.intern(kind_name));
    let stamp = dreamvm_core_actor::TraceStamp::for_seq_token(token_flags).map(|s| s.alloc(owner));
    owner.reserve_young(14);
    let ser_idx = owner.young_top;
    owner.young[ser_idx] = RawWord::tuple_header(2);
    owner.young[ser_idx + 1] = seq_counter_word(lastcnt);
    owner.young[ser_idx + 2] = seq_counter_word(serial);
    let ser_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, ser_idx);

    let info_idx = ser_idx + 3;
    owner.young[info_idx] = RawWord::tuple_header(5);
    owner.young[info_idx + 1] = kind_atom;
    owner.young[info_idx + 2] = ser_tup;
    owner.young[info_idx + 3] = sender;
    owner.young[info_idx + 4] = receiver;
    owner.young[info_idx + 5] = msg_w;
    let info_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, info_idx);

    let outer_idx = info_idx + 6;
    let fields = [seq_trace_atom, label_w, info_tup];
    let fields = match stamp {
        Some(ts) => &[fields[0], fields[1], fields[2], ts][..],
        None => &fields[..],
    };
    owner.young[outer_idx] = RawWord::tuple_header(fields.len());
    owner.young[outer_idx + 1..=outer_idx + fields.len()].copy_from_slice(fields);
    owner.young_top = outer_idx + 1 + fields.len();
    let outer_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, outer_idx);
    DetachedTerm::from_owner(owner, outer_tup)
}

/// Reports a message send to the process's `send` tracer, reloads the rooted
/// `(dst_word, msg_word)` operands across any collecting trace work, prepares
/// the sequential trace token, and returns `(seq_token, dst_word, msg_word)`
/// with relocated coordinates. `to` is the destination as written (a registered
/// name stays an atom, as `trace_send` reports it); `dst_word` is the resolved
/// receiver.
pub fn on_send(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    to: RawWord,
    mut dst_word: RawWord,
    mut msg_word: RawWord,
) -> (Option<DetachedSeqTraceToken>, RawWord, RawWord) {
    if (*kctx.gates & gate_bits::TRACE_SEND_RECV) != 0 {
        let base = env.saved_words.len();
        env.saved_words.push(dst_word);
        env.saved_words.push(msg_word);
        emit_send_trace(env, kctx, to, msg_word);
        dst_word = env.saved_words[base];
        msg_word = env.saved_words[base + 1];
        env.saved_words.truncate(base);
    }
    let seq_token = prepare_seq_send(env, kctx, dst_word, msg_word);
    (seq_token, dst_word, msg_word)
}

/// `trace_send` (`erl_trace.c`): `{trace, Pid, send, Msg, To}`, or
/// `send_to_non_existing_process` when `To` is a local pid that does not exist.
pub fn emit_send_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    to: RawWord,
    msg_word: RawWord,
) {
    let Some(atoms) = env.atoms else {
        return;
    };
    let tracers = own_tracers(env, actor_trace_flags::TF_SEND);
    if tracers.is_empty() {
        return;
    }
    let missing = to.as_pid().is_some() && to != env.self_pid && !kctx.dir.is_alive(to);
    let op = atoms.intern(if missing {
        "send_to_non_existing_process"
    } else {
        "send"
    });
    let base = env.saved_words.len();
    env.saved_words.push(msg_word);
    env.saved_words.push(to);
    for (session, trace_flags, tracer_pid) in tracers {
        let mut ran_spec = false;
        let pattern = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .event_pattern(session, false);
        let extra = match pattern {
            dreamvm_core_actor::trace_registry::EventPattern::Off => continue,
            dreamvm_core_actor::trace_registry::EventPattern::On => None,
            dreamvm_core_actor::trace_registry::EventPattern::MatchSpec(ms) => {
                ran_spec = true;
                // `trace_send`: the match spec runs over `[To, Msg]`.
                let msg = env.saved_words[base];
                let args = alloc_cons_gc(env, msg, RawWord::nil());
                let to = env.saved_words[base + 1];
                let args = alloc_cons_gc(env, to, args);
                let process_dump = ms.compiled.uses_process_dump().then(|| {
                    crate::backtrace::render_backtrace(
                        &crate::backtrace::StackView {
                            module: env.module,
                            pc: *env.pc,
                            call_frames: &env.call_frames[..],
                            saved_words: &env.saved_words[..base],
                        },
                        env.code_server,
                        env.heap,
                        atoms,
                    )
                    .into_bytes()
                });
                let host = EventTraceHost {
                    process: trace_process(env.self_pid, kctx.dir.local_node_atom(), atoms),
                    caller: None,
                    process_dump: process_dump.as_deref(),
                    session,
                    atoms,
                    dir: kctx.dir,
                    state: core::cell::RefCell::new(EventTraceState {
                        gates: &mut *kctx.gates,
                        cold: ensure_cold_state(env.cold_suspended),
                        others: Vec::new(),
                    }),
                };
                let evaluated = env
                    .heap
                    .with_heap_mut(|h| ms.compiled.evaluate(args, h, Some(atoms), &host));
                kctx.events.extend(host.state.into_inner().others);
                let Some((outcome, ov)) = evaluated else {
                    continue;
                };
                let mut message = outcome.message;
                if let Some(ov_ref) = ov {
                    if let Some(m) = message {
                        env.saved_words.push(m);
                    }
                    gc_turn_roots(env, Some(&ov_ref), 8);
                    if message.is_some() {
                        message = env.saved_words.pop();
                    }
                }
                // `{message, false}` reports nothing (`trace_send`, erl_trace.c).
                if !outcome.matched || outcome.suppress_call {
                    continue;
                }
                message
            }
        };
        // A spec may have rerouted this session's tracer or made it silent:
        // `trace_send_session` reads the tracer ref after the match.
        let (trace_flags, tracer_pid) = if ran_spec {
            match env
                .cold_suspended
                .as_deref()
                .and_then(|c| session_entry(c, session))
            {
                Some((flags, tracer)) if (flags & actor_trace_flags::TF_SILENT) == 0 => {
                    (flags, tracer)
                }
                _ => continue,
            }
        } else {
            (trace_flags, tracer_pid)
        };
        let (msg, to) = (env.saved_words[base], env.saved_words[base + 1]);
        if !admit_trace_deliver(kctx.dir, kctx.events, session, tracer_pid) {
            continue;
        }
        let mut fields = vec![RawWord::atom(op), msg, to];
        fields.extend(extra);
        let det =
            build_trace_detached_on_owner(env.heap, atoms, env.self_pid, trace_flags, &fields);
        flush_gc_traces(env, kctx.events);
        kctx.events.push(KernelTurnEvent::TraceDeliver {
            tracer: tracer_pid,
            payload: det,
            has_scheduler_id: Some((trace_flags & actor_trace_flags::TF_SCHED_NO) != 0),
        });
    }
    env.saved_words.truncate(base);
}

/// The traced process, for the `{self}` and `node()` of a trace match spec.
fn trace_process(self_pid: RawWord, node_atom: u32, atoms: &AtomTable) -> LocalProcess {
    LocalProcess {
        self_pid,
        node: if node_atom == 0 {
            atoms.intern("nonode@nohost")
        } else {
            node_atom
        },
    }
}

/// The traced process of a send or call event, whose match spec may change trace
/// flags (`db_prog_match` with the tracee as `c_p`). Its own flags change at once, as
/// OTP changes them under the process lock; another process's change waits for the
/// turn to end as a `SetTrace` event.
struct EventTraceHost<'a> {
    process: LocalProcess,
    /// `{caller}` of a traced call.
    caller: Option<(u32, u32, u32)>,
    /// Pre-rendered `{process_dump}` UTF-8 stack dump when requested by the spec.
    process_dump: Option<&'a [u8]>,
    session: Option<i64>,
    atoms: &'a AtomTable,
    dir: &'a dreamvm_core_actor::PidSlotDirectory,
    state: core::cell::RefCell<EventTraceState<'a>>,
}

struct EventTraceState<'a> {
    gates: &'a mut u32,
    cold: &'a mut dreamvm_core_actor::ColdSuspendedState,
    others: Vec<KernelTurnEvent>,
}

impl EventTraceHost<'_> {
    /// `set_tracee_flags` on this process: clears `disable`, then sets `enable` with
    /// `tracer` (its own tracer when `None`), and reports whether anything changed.
    fn set_own(&self, disable: u32, enable: u32, tracer: Option<RawWord>) -> bool {
        let mut st = self.state.borrow_mut();
        let EventTraceState { gates, cold, .. } = &mut *st;
        let before = session_entry(cold, self.session);
        let Some(own) = tracer.or(before.map(|(_, tr)| tr)) else {
            // No tracer in this session: nothing to set (`ERTS_TRACER_IS_NIL`).
            return false;
        };
        if disable != 0 {
            apply_trace_flags(gates, cold, self.session, false, disable, None, own);
        }
        if enable != 0 || tracer.is_some() {
            apply_trace_flags(gates, cold, self.session, true, enable, Some(own), own);
        }
        session_entry(cold, self.session) != before
    }

    /// Queues the change for `target`, a live process other than this one.
    fn set_other(&self, target: RawWord, how: bool, mask: u32, tracer: Option<RawWord>) {
        let mut st = self.state.borrow_mut();
        let explicit_tracer = tracer.or(session_entry(st.cold, self.session).map(|(_, t)| t));
        st.others.push(KernelTurnEvent::SetTrace {
            target,
            session: self.session,
            how,
            mask,
            explicit_tracer,
            acknowledge: false,
        });
    }

    /// The tracee a `/2` or `/3` action names: this process, another live local
    /// process, or `None` (`get_proc` fails).
    fn tracee(&self, tracee: Option<RawWord>) -> Option<Option<RawWord>> {
        match tracee {
            None => Some(None),
            Some(p) if p == self.process.self_pid => Some(None),
            Some(p) if p.as_pid().is_some() && self.dir.is_alive(p) => Some(Some(p)),
            Some(_) => None,
        }
    }

    fn flag_mask(&self, flag: u32) -> u32 {
        self.atoms
            .resolve(flag)
            .map_or(0, |name| trace_flag_mask(&name))
    }
}

impl Host for EventTraceHost<'_> {
    fn self_pid(&self) -> RawWord {
        self.process.self_pid
    }

    fn node(&self) -> u32 {
        self.process.node
    }

    fn caller(&self) -> Option<(u32, u32, u32)> {
        self.caller
    }

    fn process_dump(&self) -> Option<&[u8]> {
        self.process_dump
    }

    fn change_trace(&self, change: TraceChange<'_>) -> TraceAnswer {
        use dreamvm_core_heap::match_spec::TraceFlagItem;
        let answer = match change {
            // `erts_change_proc_trace_session_flags` on the session's own entry.
            TraceChange::Silent(on) => {
                let mut st = self.state.borrow_mut();
                let session = self.session;
                let cold = &mut *st.cold;
                let flags = match session {
                    None => cold.tracer_pid.is_some().then_some(&mut cold.trace_flags),
                    Some(id) => cold
                        .session_tracers
                        .iter_mut()
                        .find(|t| t.session == id)
                        .map(|t| &mut t.flags),
                };
                if let Some(flags) = flags {
                    if on {
                        *flags |= actor_trace_flags::TF_SILENT;
                    } else {
                        *flags &= !actor_trace_flags::TF_SILENT;
                    }
                }
                Some(true)
            }
            // `matchEnableTrace(2)`/`matchDisableTrace(2)`: the tracee keeps (or, for
            // another process, gets) this process's tracer in the session.
            TraceChange::Flag {
                enable,
                tracee,
                flag,
            } => {
                let mask = self.flag_mask(flag);
                match self.tracee(tracee) {
                    None => None,
                    Some(None) => {
                        let (d, e) = if enable { (0, mask) } else { (mask, 0) };
                        self.set_own(d, e, None);
                        Some(true)
                    }
                    Some(Some(other)) => {
                        self.set_other(other, enable, mask, None);
                        Some(true)
                    }
                }
            }
            // `matchTrace2`/`matchTrace3` and `set_match_trace`.
            TraceChange::Trace {
                tracee,
                disable,
                enable,
            } => {
                let mut tracer = None;
                let mut masks = [0u32; 2];
                for (mask, items) in masks.iter_mut().zip([disable, enable]) {
                    for &item in items {
                        match item {
                            TraceFlagItem::Flag(flag) => *mask |= self.flag_mask(flag),
                            // A session with its own tracer takes no tracer tuple.
                            TraceFlagItem::Tracer(_) if self.session.is_some() => {
                                return TraceAnswer::Fail;
                            }
                            TraceFlagItem::Tracer(t) => tracer = Some(t),
                        }
                    }
                }
                let [d, e] = masks;
                // `erts_is_tracer_enabled`: a tracer process must be alive.
                if let Some(t) = tracer
                    && t.as_pid().is_some()
                    && t != self.process.self_pid
                    && !self.dir.is_alive(t)
                {
                    return TraceAnswer::Fail;
                }
                match self.tracee(tracee) {
                    None => None,
                    Some(None) => Some(self.set_own(d, e, tracer)),
                    Some(Some(other)) => {
                        if d != 0 {
                            self.set_other(other, false, d, tracer);
                        }
                        if e != 0 || tracer.is_some() {
                            self.set_other(other, true, e, tracer);
                        }
                        Some(true)
                    }
                }
            }
        };
        answer.map_or(TraceAnswer::Fail, TraceAnswer::Value)
    }
}

/// Runs a message-event match spec over `args` for a process between turns: `None`
/// when it does not match or answers `{message, false}`, otherwise the
/// `{message, X}` term to append, if any.
/// A term the evaluation spilled past young space is moved onto `heap`.
pub fn eval_event_ms_on_heap(
    heap: &mut RegionOwner,
    atoms: &AtomTable,
    spec: &CompiledTraceMatchSpec,
    args: &[RawWord],
    process: &LocalProcess,
) -> Option<Option<RawWord>> {
    struct BetweenTurnsHost<'a> {
        process: &'a LocalProcess,
        process_dump: Option<&'a [u8]>,
    }
    impl Host for BetweenTurnsHost<'_> {
        fn self_pid(&self) -> RawWord {
            self.process.self_pid
        }
        fn node(&self) -> u32 {
            self.process.node
        }
        fn process_dump(&self) -> Option<&[u8]> {
            self.process_dump
        }
    }
    let dump_bytes = spec.uses_process_dump().then(|| {
        let pid_str = dreamvm_core_heap::term_printer::local_pid_text(process.self_pid)
            .unwrap_or_else(|| "<0.0.0>".to_owned());
        format!("=proc:{pid_str}\nState: Running\n").into_bytes()
    });
    let host = BetweenTurnsHost {
        process,
        process_dump: dump_bytes.as_deref(),
    };
    heap.reserve_young(2 * args.len() + 1024);
    let mut list = RawWord::nil();
    for &arg in args.iter().rev() {
        let idx = heap.young_top;
        heap.young[idx] = arg;
        heap.young[idx + 1] = list;
        heap.young_top = idx + 2;
        list = RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_YOUNG, idx);
    }
    let from = heap.young_top;
    let (outcome, ov) = heap.with_heap_mut(|h| spec.evaluate(list, h, Some(atoms), &host))?;
    let mut message = outcome.message;
    if let (Some(ov), Some(word)) = (ov, message.as_mut()) {
        heap.absorb_overflow(ov, from, core::slice::from_mut(word));
    }
    (outcome.matched && !outcome.suppress_call).then_some(message)
}

/// `trace_send` (`erl_trace.c`) for a message a Rust home sent between BEAM
/// turns: `{trace, Pid, send, Msg, To}`, or `send_to_non_existing_process`
/// when `To` is a local pid that does not exist. Returns each event with its
/// tracer; a session's queue budget counts the `staged` events not yet sent
/// and the events this call built before.
#[allow(clippy::too_many_arguments)]
pub fn build_send_trace(
    heap: &mut RegionOwner,
    cold: Option<&dreamvm_core_actor::ColdSuspendedState>,
    atoms: &AtomTable,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    staged: &[KernelTurnEvent],
    pid: RawWord,
    to: RawWord,
    msg_word: RawWord,
) -> Vec<(RawWord, DetachedTerm, bool)> {
    let Some(cold) = cold else {
        return Vec::new();
    };
    let tracers: Vec<_> = dreamvm_core_actor::tracers_with(cold, actor_trace_flags::TF_SEND)
        .filter(|&(_, _, tr)| tr != pid)
        .collect();
    let missing = to.as_pid().is_some() && to != pid && !dir.is_alive(to);
    let op = atoms.intern(if missing {
        "send_to_non_existing_process"
    } else {
        "send"
    });
    let mut out: Vec<(RawWord, DetachedTerm, bool)> = Vec::new();
    for (session, flags, tracer) in tracers {
        let pattern = dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .event_pattern(session, false);
        let extra = match pattern {
            dreamvm_core_actor::trace_registry::EventPattern::Off => continue,
            dreamvm_core_actor::trace_registry::EventPattern::On => None,
            dreamvm_core_actor::trace_registry::EventPattern::MatchSpec(ms) => {
                // `trace_send`: the match spec runs over `[To, Msg]`.
                let process = trace_process(pid, dir.local_node_atom(), atoms);
                match eval_event_ms_on_heap(heap, atoms, &ms.compiled, &[to, msg_word], &process) {
                    None => continue,
                    Some(extra) => extra,
                }
            }
        };
        let in_batch = out.iter().filter(|&&(t, _, _)| t == tracer).count();
        if !admit_trace_batch_count(dir, staged, in_batch, session, tracer) {
            continue;
        }
        let mut fields = vec![RawWord::atom(op), msg_word, to];
        fields.extend(extra);
        let det = build_trace_detached_on_owner(heap, atoms, pid, flags, &fields);
        out.push((tracer, det, (flags & actor_trace_flags::TF_SCHED_NO) != 0));
    }
    out
}

/// `trace_receive` (`erl_trace.c`): `{trace, Pid, 'receive', Msg}` as a message
/// enters the queue of a process traced with `'receive'`. Returns each event with
/// its tracer, none when no session receive-traces the process; a session's
/// queue budget counts the `staged` events not yet sent and the events this
/// call built before.
#[allow(clippy::too_many_arguments)]
pub fn build_receive_trace(
    heap: &mut RegionOwner,
    cold: Option<&dreamvm_core_actor::ColdSuspendedState>,
    atoms: &AtomTable,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    staged: &[KernelTurnEvent],
    pid: RawWord,
    sender: RawWord,
    msg_word: RawWord,
) -> Vec<(RawWord, DetachedTerm, bool)> {
    let Some(cold) = cold else {
        return Vec::new();
    };
    let tracers: Vec<_> = dreamvm_core_actor::tracers_with(cold, actor_trace_flags::TF_RECEIVE)
        .filter(|&(_, _, tr)| tr != pid)
        .collect();
    let mut out: Vec<(RawWord, DetachedTerm, bool)> = Vec::new();
    for (session, flags, tracer) in tracers {
        let pattern = dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .event_pattern(session, true);
        let extra = match pattern {
            dreamvm_core_actor::trace_registry::EventPattern::Off => continue,
            dreamvm_core_actor::trace_registry::EventPattern::On => None,
            dreamvm_core_actor::trace_registry::EventPattern::MatchSpec(ms) => {
                // `trace_receive`: the match spec runs over `[Node, Sender, Msg]`.
                let node = RawWord::atom(match dir.local_node_atom() {
                    0 => atoms.intern("nonode@nohost"),
                    n => n,
                });
                let sender = if sender.as_pid().is_some() || sender.as_port().is_some() {
                    sender
                } else {
                    RawWord::atom(ATOM_UNDEFINED)
                };
                let process = trace_process(pid, dir.local_node_atom(), atoms);
                match eval_event_ms_on_heap(
                    heap,
                    atoms,
                    &ms.compiled,
                    &[node, sender, msg_word],
                    &process,
                ) {
                    None => continue,
                    Some(extra) => extra,
                }
            }
        };
        let in_batch = out.iter().filter(|&&(t, _, _)| t == tracer).count();
        if !admit_trace_batch_count(dir, staged, in_batch, session, tracer) {
            continue;
        }
        let mut fields = vec![RawWord::atom(atoms.intern("receive")), msg_word];
        fields.extend(extra);
        let det = build_trace_detached_on_owner(heap, atoms, pid, flags, &fields);
        out.push((tracer, det, (flags & actor_trace_flags::TF_SCHED_NO) != 0));
    }
    out
}

pub fn prepare_seq_send(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    dst_word: RawWord,
    msg_word: RawWord,
) -> Option<DetachedSeqTraceToken> {
    if (*kctx.gates & gate_bits::SEQ_CAUSAL) == 0
        && env
            .cold_suspended
            .as_ref()
            .is_none_or(|c| c.seq_token.is_none())
    {
        return None;
    }
    let cur_ep = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    let cold = env.cold_suspended.as_mut()?;
    let mut tok = cold.seq_token?;
    cold.seq_trace_clock = cold.seq_trace_clock.wrapping_add(1);
    tok.serial = cold.seq_trace_clock;
    tok.lastcnt = cold.seq_trace_lastcnt;
    tok.sender = env.self_pid;
    cold.seq_token = Some(tok);

    let det_label = DetachedTerm::from_owner(env.heap, tok.label);
    if (tok.flags & SEQ_SEND) != 0
        && let Some(atoms) = env.atoms
        && let Some(seq_tracer) = kctx
            .dir
            .get_system_seq_tracer()
            .filter(|&tr| tr != env.self_pid && !seq_trace_hidden(env))
    {
        let recv_id = if dst_word.as_pid().is_some() {
            dst_word
        } else if let Some(ref_id) = dreamvm_core_actor::read_local_ref_id(env.heap, dst_word)
            && let Some((sched_id, slot_idx, _)) = unpack_alias_ref_id(ref_id)
        {
            RawWord::local_pid(sched_id, 1, slot_idx)
        } else {
            dst_word
        };
        let ev_det = build_seq_trace_event_detached(
            env.heap,
            atoms,
            tok.flags,
            tok.label,
            "send",
            tok.lastcnt,
            tok.serial,
            env.self_pid,
            recv_id,
            msg_word,
        );
        flush_gc_traces(env, kctx.events);
        kctx.events.push(KernelTurnEvent::TraceDeliver {
            tracer: seq_tracer,
            payload: ev_det,
            has_scheduler_id: None,
        });
    }

    Some(DetachedSeqTraceToken {
        flags: tok.flags,
        label: det_label,
        serial: tok.serial,
        sender: DetachedTerm::immediate(tok.sender),
        lastcnt: tok.lastcnt,
        reset_epoch: cur_ep,
    })
}

/// The requester's token for a distributed spawn request, which OTP presents as
/// two sends (`dsig_send_spawn_request`, `dist.c`): the clock advances once for
/// the request and once for the argument list. The distribution layer traces
/// both sends, since only it knows the options that go out on the wire.
pub fn prepare_seq_spawn_request(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
) -> Option<dreamvm_core_actor::kernel::SpawnSeqTrace> {
    if (*kctx.gates & gate_bits::SEQ_CAUSAL) == 0
        && env
            .cold_suspended
            .as_ref()
            .is_none_or(|c| c.seq_token.is_none())
    {
        return None;
    }
    let cur_ep = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    let sensitive = seq_trace_hidden(env);
    let cold = env.cold_suspended.as_mut()?;
    let mut tok = cold.seq_token?;
    let first_serial = cold.seq_trace_clock.wrapping_add(1);
    cold.seq_trace_clock = first_serial.wrapping_add(1);
    tok.serial = cold.seq_trace_clock;
    tok.lastcnt = cold.seq_trace_lastcnt;
    tok.sender = env.self_pid;
    cold.seq_token = Some(tok);
    let tracer = ((tok.flags & SEQ_SEND) != 0 && !sensitive)
        .then(|| kctx.dir.get_system_seq_tracer())
        .flatten()
        .filter(|&tr| tr != env.self_pid);
    Some(dreamvm_core_actor::kernel::SpawnSeqTrace {
        token: DetachedSeqTraceToken {
            flags: tok.flags,
            label: DetachedTerm::from_owner(env.heap, tok.label),
            serial: tok.serial,
            sender: DetachedTerm::immediate(tok.sender),
            lastcnt: tok.lastcnt,
            reset_epoch: cur_ep,
        },
        first_serial,
        tracer,
    })
}

/// Removes the matched message at `(msg_head, save_cursor)` and updates receiver
/// `seq_trace` state.
pub fn exec_remove_message_traced(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    _reds: &mut u32,
) {
    remove_message(env, kctx);
    crate::beam_ops::save_call(env, dreamvm_core_actor::SavedCall::Receive);
}

fn remove_message(env: &mut InterpTurnEnv<'_, '_>, kctx: Option<&mut KernelTurnCtx<'_>>) {
    let abs = (*env.msg_head as usize) + (*env.save_cursor as usize);
    let msg_word = env
        .mailbox
        .entries
        .get(abs)
        .copied()
        .unwrap_or(RawWord::nil());
    let (arrived, arrived_causal) = env
        .mailbox
        .remove_at_cursor_with_seq_and_causal(env.msg_head, env.save_cursor);

    let Some(kc) = kctx else {
        return;
    };
    if (*kc.gates & gate_bits::FLIGHT_RING) != 0 {
        let msg_fp32 = crate::provenance::fingerprint_word_32(env.heap, msg_word);
        kc.events
            .push(crate::cluster::KernelTurnEvent::MessageReceived { msg_fp32 });
    }
    if (*kc.gates & gate_bits::STATE_LINEAGE) != 0 {
        let msg_hash = crate::provenance::digest_word_bounded(env.heap, msg_word, 4);
        // Only tokens delivered with this message can establish its sender.
        let causal_sender = match &arrived_causal {
            dreamvm_core_actor::MessageCausalToken::Token(token)
                if token.parent_pid.as_pid().is_some() =>
            {
                Some(token.parent_pid)
            }
            _ => None,
        };
        let seq_sender = match &arrived {
            Some(dreamvm_core_actor::MessageSeqToken::Token(token))
                if token.reset_epoch >= kc.dir.seq_reset_epoch() =>
            {
                match &token.sender {
                    DetachedTerm::Immediate(pid) if pid.as_pid().is_some() => Some(*pid),
                    _ => None,
                }
            }
            _ => None,
        };
        let sender_pid = causal_sender
            .or(seq_sender)
            .or_else(|| {
                if matches!(
                    arrived_causal,
                    dreamvm_core_actor::MessageCausalToken::Reset
                ) {
                    crate::provenance::flight_sender_candidate(
                        kc.dir,
                        env.self_pid,
                        crate::provenance::fingerprint_from_digest(msg_hash),
                    )
                } else {
                    None
                }
            })
            .unwrap_or(RawWord::NIL);
        let cold = ensure_cold_state(env.cold_suspended);
        let lineage = cold
            .state_lineage
            .get_or_insert_with(|| Box::new(dreamvm_core_actor::StateLineageRing::new()));
        lineage.note_inbound_message(sender_pid, msg_hash);
    }
    crate::provenance::apply_received_causal_token(kc.gates, env.cold_suspended, arrived_causal);
    let cur_ep = sync_actor_seq_epoch(env.cold_suspended, kc.gates, kc.dir);
    let arrived = match arrived {
        // A system message, such as a `DOWN`, leaves the token as it is.
        Some(dreamvm_core_actor::MessageSeqToken::Preserve) => return,
        Some(dreamvm_core_actor::MessageSeqToken::Token(tok)) => Some(tok),
        None => None,
    };
    if let Some(det_tok) = arrived.filter(|t| t.reset_epoch >= cur_ep) {
        kc.dir.note_seq_token();
        env.saved_words.push(msg_word);
        let label_w = det_tok.label.materialize_into(env.heap);
        env.saved_words.push(label_w);
        let sender_w = det_tok.sender.materialize_into(env.heap);
        let label_w = env.saved_words.pop().unwrap_or(label_w);
        let msg_reloc = env.saved_words.pop().unwrap_or(msg_word);
        *kc.gates |= gate_bits::SEQ_CAUSAL;
        let cold = ensure_cold_state(env.cold_suspended);
        cold.seq_reset_epoch = cur_ep;
        if det_tok.serial > cold.seq_trace_clock {
            cold.seq_trace_clock = det_tok.serial;
        }
        cold.seq_trace_lastcnt = det_tok.serial;
        cold.seq_token = Some(ActorSeqToken {
            flags: det_tok.flags,
            label: label_w,
            serial: det_tok.serial,
            sender: sender_w,
            lastcnt: det_tok.lastcnt,
        });

        if (det_tok.flags & SEQ_RECEIVE) != 0
            && let Some(atoms) = env.atoms
            && let Some(seq_tracer) = kc
                .dir
                .get_system_seq_tracer()
                .filter(|&tr| tr != env.self_pid && !seq_trace_hidden(env))
        {
            let ev_det = build_seq_trace_event_detached(
                env.heap,
                atoms,
                det_tok.flags,
                label_w,
                "receive",
                det_tok.lastcnt,
                det_tok.serial,
                sender_w,
                env.self_pid,
                msg_reloc,
            );
            flush_gc_traces(env, kc.events);
            kc.events.push(KernelTurnEvent::TraceDeliver {
                tracer: seq_tracer,
                payload: ev_det,
                has_scheduler_id: None,
            });
        }
    } else if env
        .cold_suspended
        .as_ref()
        .is_some_and(|c| c.seq_token.is_some())
        && let Some(cold) = env.cold_suspended.as_mut()
    {
        cold.seq_token = None;
        if cold.causal_token.is_none() {
            *kc.gates &= !gate_bits::SEQ_CAUSAL;
        }
    }
}

/// The sequentially traced side of a spawn (`erl_create_process`, `erl_process.c`). The
/// request travels from parent to child as the parent's next message, the reply back as the
/// child's first.
pub struct SeqSpawn {
    flags: u8,
    reset_epoch: u64,
    /// The parent's last count and the request's serial.
    lastcnt: u64,
    serial: u64,
    /// The system sequential tracer, when it takes the spawn's events.
    pub tracer: Option<RawWord>,
}

impl SeqSpawn {
    const fn reply_serial(&self) -> u64 {
        self.serial.wrapping_add(1)
    }

    /// The clock, last count and token `child` starts with. It has sent its reply, whether
    /// or not anyone asked for one.
    pub fn child_token(
        &self,
        env: &mut InterpTurnEnv<'_, '_>,
        child: RawWord,
    ) -> (u64, u64, DetachedSeqTraceToken) {
        let label = self.label(env);
        let token = DetachedSeqTraceToken {
            flags: self.flags,
            label: DetachedTerm::from_owner(env.heap, label),
            serial: self.reply_serial(),
            sender: DetachedTerm::immediate(child),
            lastcnt: self.serial,
            reset_epoch: self.reset_epoch,
        };
        (self.reply_serial(), self.serial, token)
    }

    /// A synchronous spawn counts the reply as received; the parent's token stays the
    /// request's.
    pub fn absorb_reply(&self, env: &mut InterpTurnEnv<'_, '_>) {
        let cold = ensure_cold_state(env.cold_suspended);
        cold.seq_trace_clock = self.reply_serial();
        cold.seq_trace_lastcnt = self.reply_serial();
    }

    /// The parent's label, where its last collection left it.
    fn label(&self, env: &InterpTurnEnv<'_, '_>) -> RawWord {
        env.cold_suspended
            .as_ref()
            .and_then(|cold| cold.seq_token)
            .map_or(RawWord::NIL, |token| token.label)
    }

    fn report(
        &self,
        env: &mut InterpTurnEnv<'_, '_>,
        kctx: &mut KernelTurnCtx<'_>,
        (kind, flag): (&str, u8),
        counters: (u64, u64),
        (from, to): (RawWord, RawWord),
        msg: RawWord,
    ) {
        let (Some(tracer), Some(atoms)) = (self.tracer, env.atoms) else {
            return;
        };
        if self.flags & flag == 0 {
            return;
        }
        let label = self.label(env);
        let (lastcnt, serial) = counters;
        let payload = build_seq_trace_event_detached(
            env.heap, atoms, self.flags, label, kind, lastcnt, serial, from, to, msg,
        );
        flush_gc_traces(env, kctx.events);
        kctx.events.push(KernelTurnEvent::TraceDeliver {
            tracer,
            payload,
            has_scheduler_id: None,
        });
    }
}

/// Advances the token of a process about to spawn, or returns `None` without one.
pub fn begin_seq_spawn(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
) -> Option<SeqSpawn> {
    env.cold_suspended.as_ref()?.seq_token?;
    let reset_epoch = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    let is_hidden = seq_trace_hidden(env);
    let cold = env.cold_suspended.as_mut()?;
    let token = cold.seq_token.as_mut()?;
    cold.seq_trace_clock = cold.seq_trace_clock.wrapping_add(1);
    token.serial = cold.seq_trace_clock;
    token.lastcnt = cold.seq_trace_lastcnt;
    token.sender = env.self_pid;
    let tracer = (!is_hidden && token.flags & (SEQ_SEND | SEQ_RECEIVE) != 0)
        .then(|| kctx.dir.get_system_seq_tracer())
        .flatten()
        .filter(|&tracer| tracer != env.self_pid);
    Some(SeqSpawn {
        flags: token.flags,
        reset_epoch,
        lastcnt: token.lastcnt,
        serial: token.serial,
        tracer,
    })
}

/// Reports `{spawn_request, Ref, Parent, GroupLeader, {M, F, Arity}, Opts, Tag, Args}` as
/// sent and received. `roots` indexes the saved words that hold `Tag`, `Args` and `Opts`.
pub(crate) fn trace_seq_spawn_request(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    seq: &SeqSpawn,
    child: RawWord,
    (ref_id, leader, (module, function, arity)): (u64, RawWord, (u32, u32, usize)),
    roots: usize,
) {
    let (Some(_), Some(atoms)) = (seq.tracer, env.atoms) else {
        return;
    };
    let parent = env.self_pid;
    env.saved_words.push(leader);
    let ref_w = crate::cluster::alloc_local_ref_gc(env, ref_id);
    env.saved_words.push(ref_w);
    let mfa = [
        RawWord::atom(module),
        RawWord::atom(function),
        RawWord::small(arity as i64),
    ];
    let mfa = alloc_tuple_gc(env, &mfa);
    let ref_w = env.saved_words.pop().unwrap_or(ref_w);
    let leader = env.saved_words.pop().unwrap_or(leader);
    let [tag, args, opts] = [0, 1, 2].map(|i| env.saved_words[roots + i]);
    let name = RawWord::atom(atoms.intern("spawn_request"));
    let request = alloc_tuple_gc(env, &[name, ref_w, parent, leader, mfa, opts, tag, args]);
    let counters = (seq.lastcnt, seq.serial);
    for kind in [("send", SEQ_SEND), ("receive", SEQ_RECEIVE)] {
        seq.report(env, kctx, kind, counters, (parent, child), request);
    }
}

/// Reports the child's `reply` as sent, and as received by a synchronous spawn. The caller
/// of `spawn_request` receives it like any other message.
pub(crate) fn trace_seq_spawn_reply(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    seq: &SeqSpawn,
    child: RawWord,
    reply: RawWord,
    is_received: bool,
) {
    let ends = (child, env.self_pid);
    let counters = (seq.serial, seq.reply_serial());
    seq.report(env, kctx, ("send", SEQ_SEND), counters, ends, reply);
    if is_received {
        seq.report(env, kctx, ("receive", SEQ_RECEIVE), counters, ends, reply);
    }
}

/// Evaluates trace, `seq_trace`, `system_flag`, `erts_internal`, and process-registry BIFs.
pub fn try_eval_trace_or_reg_bif<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: &mut u32,
    mod_name: &str,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    match (mod_name, fname, arity) {
        ("erlang", "register", 2) => Some(eval_register(env, kctx, pc, *reds)),
        ("erlang", "unregister", 1) => Some(eval_unregister(env, kctx, pc, *reds)),
        ("erlang", "whereis", 1) => Some(eval_whereis(env, kctx, pc, *reds)),
        ("erlang", "registered", 0) => Some(eval_registered(env, kctx)),
        // `erlang:trace/3` and `erlang:trace_pattern/2,3` run erlang.erl's own
        // wrappers, which load a `{tracer | meta, Module, State}` module first
        // (`ensure_tracer_module_loaded`) and then call these. A VM without
        // erlang.beam runs the same wrappers natively.
        ("erts_internal", "trace", 3) => Some(eval_erlang_trace(env, kctx, pc, *reds, None)),
        ("erlang", "trace", 3) | ("erlang", "trace_pattern", 2 | 3)
            if !erlang_beam_exports(env, fname, arity) =>
        {
            Some(eval_native_trace_wrapper(env, kctx, pc, reds, fname, arity))
        }
        ("erts_internal", "trace", 4) => Some(eval_session_trace(env, kctx, pc, *reds)),
        ("erts_internal", "trace_pattern", 3) if is_event_atom(env, env.regs[0]) => {
            Some(eval_event_pattern(
                env,
                kctx,
                pc,
                *reds,
                None,
                env.regs[0],
                env.regs[1],
                env.regs[2],
            ))
        }
        ("erts_internal", "trace_pattern", 4) if is_event_atom(env, env.regs[1]) => {
            let Some((weak_id, _)) = crate::system_trace::lookup_session(env, kctx, env.regs[0])
            else {
                return Some(Err(raise_session_badarg(
                    env,
                    pc,
                    *reds,
                    "trace_pattern",
                    4,
                )));
            };
            Some(eval_event_pattern(
                env,
                kctx,
                pc,
                *reds,
                Some(weak_id),
                env.regs[1],
                env.regs[2],
                env.regs[3],
            ))
        }
        ("erts_internal", "trace_pattern", 3) => {
            let args = [env.regs[0], env.regs[1], env.regs[2]];
            Some(eval_trace_pattern(env, kctx.dir, pc, *reds, None, args))
        }
        ("erts_internal", "trace_pattern", 4) => {
            let Some((weak_id, tracer)) =
                crate::system_trace::lookup_session(env, kctx, env.regs[0])
            else {
                return Some(Err(raise_session_badarg(
                    env,
                    pc,
                    *reds,
                    "trace_pattern",
                    4,
                )));
            };
            let args = [env.regs[1], env.regs[2], env.regs[3]];
            Some(eval_trace_pattern(
                env,
                kctx.dir,
                pc,
                *reds,
                Some((weak_id, tracer)),
                args,
            ))
        }
        // `trace:session_info/1`: which sessions trace something.
        ("erts_internal", "trace_info", 3)
            if env.regs[0].as_atom() == env.atoms.map(|a| a.intern("any")) =>
        {
            let (what, key) = (env.regs[1], env.regs[2]);
            Some(eval_session_info(env, kctx, pc, *reds, what, key))
        }
        ("erts_internal", "trace_info", 3) if is_event_atom(env, env.regs[1]) => {
            let session = if env.regs[0].as_atom() == env.atoms.map(|a| a.intern("legacy")) {
                None
            } else {
                match crate::system_trace::lookup_session(env, kctx, env.regs[0]) {
                    Some((weak_id, _)) => Some(weak_id),
                    None => {
                        return Some(Err(raise_session_badarg(env, pc, *reds, "trace_info", 3)));
                    }
                }
            };
            Some(eval_event_info(
                env,
                kctx,
                pc,
                *reds,
                session,
                env.regs[1],
                env.regs[2],
            ))
        }
        ("erlang", "trace_info", 2) if is_event_atom(env, env.regs[0]) => Some(eval_event_info(
            env,
            kctx,
            pc,
            *reds,
            None,
            env.regs[0],
            env.regs[1],
        )),
        ("erlang", "trace_info", 2) => {
            let (subj, item) = (env.regs[0], env.regs[1]);
            Some(eval_trace_info(env, kctx, pc, *reds, None, subj, item))
        }
        ("erts_internal", "trace_info", 3) => {
            let session = if env.regs[0].as_atom() == env.atoms.map(|a| a.intern("legacy")) {
                None
            } else {
                match crate::system_trace::lookup_session(env, kctx, env.regs[0]) {
                    Some((weak_id, _)) => Some(weak_id),
                    None => {
                        return Some(Err(raise_session_badarg(env, pc, *reds, "trace_info", 3)));
                    }
                }
            };
            let (subj, item) = (env.regs[1], env.regs[2]);
            Some(eval_trace_info(env, kctx, pc, *reds, session, subj, item))
        }
        ("erlang", "match_spec_test", 3) => Some(eval_match_spec_test(env, kctx, pc, *reds)),
        ("erlang", "seq_trace", 2) => Some(eval_seq_trace(env, kctx, pc, *reds)),
        ("erlang", "seq_trace_info", 1) => Some(eval_seq_trace_info(env, kctx, pc, *reds)),
        ("erlang", "seq_trace_print", 1) => Some(eval_seq_trace_print(env, kctx, false)),
        ("erlang", "seq_trace_print", 2) => Some(eval_seq_trace_print(env, kctx, true)),
        ("erlang", "system_flag", 2) => {
            let res = eval_system_flag(env, kctx, pc, *reds);
            if res.as_ref().is_some_and(Result::is_ok)
                && kctx
                    .dir
                    .running_scheduler(env.self_pid)
                    .is_some_and(|s| s != 0 && usize::from(s) >= kctx.dir.online_schedulers())
            {
                *reds = 0;
            }
            res
        }
        ("erts_internal", "garbage_collect", 1) => {
            let mode = env.regs[0];
            let is_major = env
                .atoms
                .and_then(|a| mode.as_atom().and_then(|id| a.resolve(id)))
                .as_deref()
                != Some("minor");
            run_gc_with_trace(env, Some(kctx), |e| {
                e.live_x_regs().fill(RawWord::nil());
                if is_major {
                    gc_turn_roots_full(e, 0, false);
                } else {
                    gc_turn_roots(e, None, 0);
                }
            });
            if exceeds_max_heap_kill(env) {
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Some(Err(Err(TurnOutcome::fault(
                    dreamvm_core_code::FAULT_MAX_HEAP_KILLED,
                ))));
            }
            Some(Ok(RawWord::atom(ATOM_TRUE)))
        }
        _ => crate::system_trace::try_eval(env, kctx, pc, *reds, mod_name, fname, arity),
    }
}

fn eval_register(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let name_w = env.regs[0];
    let pid_w = env.regs[1];
    let Some(name_atom) = name_w.as_atom().filter(|&a| a != ATOM_UNDEFINED) else {
        return raise_reg_badarg(env, pc, reds, "register", &[name_w, pid_w]);
    };
    // `register_2` reports a process that already has a name as `registered_name`.
    if pid_w.as_pid().is_some()
        && kctx.dir.registered_name_of(pid_w).is_some()
        && kctx.dir.whereis_name(name_atom).is_none()
    {
        let (erl_a, reg_a) = env
            .atoms
            .map_or((0, 0), |a| (a.intern("erlang"), a.intern("register")));
        return Err(crate::beam_ops::raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            erl_a,
            reg_a,
            &[name_w, pid_w],
            Some("erl_erts_errors"),
            Some("registered_name"),
        ));
    }
    if (pid_w.as_pid().is_none() && pid_w.as_port().is_none())
        || !kctx.dir.register_name(name_atom, pid_w)
    {
        return raise_reg_badarg(env, pc, reds, "register", &[name_w, pid_w]);
    }
    if pid_w.as_pid().is_some()
        && kctx
            .dir
            .any_recent_crash
            .load(core::sync::atomic::Ordering::Relaxed)
    {
        let now_ns = env.timer_wheel.current_ms.saturating_mul(1_000_000);
        if kctx.dir.should_auto_arm_shadow(
            dreamvm_core_actor::RecentCrashKey::RegisteredName(name_atom),
            now_ns,
        ) {
            if pid_w == env.self_pid {
                *kctx.gates |= dreamvm_core_actor::gate_bits::SHADOW_STACK
                    | dreamvm_core_actor::gate_bits::JIT_EXCLUDE;
                let cold = env
                    .cold_suspended
                    .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
                if cold.shadow_ring.is_none() {
                    cold.shadow_ring = Some(Box::new(dreamvm_core_actor::ShadowRing::new()));
                }
                cold.shadow_backtrace_depth = Some(32);
            } else {
                let _ = kctx.dir.send_signal(
                    pid_w,
                    dreamvm_core_actor::SignalEnvelope::DebugControl(
                        dreamvm_core_actor::DebugControlOp::ArmShadow {
                            head_cap: dreamvm_core_actor::SHADOW_HEAD_CAP,
                            tail_cap: dreamvm_core_actor::SHADOW_TAIL_CAP,
                            backtrace_depth: Some(32),
                            include_in_beam_stacktrace: false,
                        },
                    ),
                );
            }
        }
    }
    if let Some(cs) = env.code_server {
        if name_atom == dreamvm_core_word::ATOM_INIT && pid_w.as_pid().is_some() {
            let _ = cs.boot_init.set(pid_w);
        } else if env.atoms.and_then(|a| a.resolve(name_atom)).as_deref()
            == Some("application_controller")
        {
            cs.real_application_controller
                .store(true, core::sync::atomic::Ordering::Release);
        }
    }
    proc_trace_name_event(env, kctx, pid_w, "register", name_atom);
    Ok(RawWord::atom(ATOM_TRUE))
}

fn eval_unregister(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let name_w = env.regs[0];
    let Some(name_atom) = name_w.as_atom() else {
        return raise_reg_badarg(env, pc, reds, "unregister", &[name_w]);
    };
    let owner = kctx.dir.whereis_name(name_atom);
    if !kctx.dir.unregister_name(name_atom) {
        return raise_reg_badarg(env, pc, reds, "unregister", &[name_w]);
    }
    if let Some(cs) = env.code_server
        && env.atoms.and_then(|a| a.resolve(name_atom)).as_deref() == Some("application_controller")
    {
        cs.real_application_controller
            .store(false, core::sync::atomic::Ordering::Release);
    }
    if let Some(owner) = owner {
        proc_trace_name_event(env, kctx, owner, "unregister", name_atom);
    }
    Ok(RawWord::atom(ATOM_TRUE))
}

/// `{trace, Owner, What, Name}` for the process a name was registered to or
/// taken from: from the caller's tracers when it is the caller, otherwise as a
/// signal the owner turns into its own trace event.
fn proc_trace_name_event(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    owner: RawWord,
    what: &str,
    name: u32,
) {
    if owner == env.self_pid {
        emit_proc_trace_event(env, kctx, what, RawWord::atom(name));
    } else if owner.as_pid().is_some()
        && let Some(atoms) = env.atoms
    {
        // Queued with this turn's other signals, so it follows an earlier `trace/3`.
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target: owner,
            signal: dreamvm_core_actor::kernel::SignalEnvelope::ProcTrace {
                what: atoms.intern(what),
                name,
            },
            dead_reply: None,
        });
    }
}

fn eval_whereis(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let name_w = env.regs[0];
    let Some(name_atom) = name_w.as_atom() else {
        return raise_reg_badarg(env, pc, reds, "whereis", &[name_w]);
    };
    Ok(kctx
        .dir
        .whereis_name(name_atom)
        .unwrap_or(RawWord::atom(ATOM_UNDEFINED)))
}

fn eval_registered(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let names = kctx.dir.registered_names();
    let mut list = RawWord::nil();
    for a in names.into_iter().rev() {
        env.saved_words.push(list);
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, RawWord::atom(a), prev);
    }
    Ok(list)
}

fn raise_reg_badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    args: &[RawWord],
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let erl_a = env.atoms.map_or(0, |a| a.intern("erlang"));
    let fn_a = env.atoms.map_or(0, |a| a.intern(fname));
    Err(raise_bif_error_with_frame(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        erl_a,
        fn_a,
        args,
        Some("erl_erts_errors"),
    ))
}

/// The session a trace call addresses: `None` is the legacy session of
/// `erlang:trace/3`; `Some((weak_id, tracer))` a dynamic one with its tracer.
type TraceSessionArg = Option<(i64, Option<RawWord>)>;

/// Every process flag bit, as `all` sets them (`TRACEE_FLAGS`, erl_bif_trace.c).
const TF_ALL: u32 = actor_trace_flags::TF_ACTIVE_MASK
    | actor_trace_flags::TF_INHERIT_MASK
    | actor_trace_flags::TF_TS_MASK
    | actor_trace_flags::TF_ARITY
    | actor_trace_flags::TF_RETURN_TO
    | actor_trace_flags::TF_SILENT
    | actor_trace_flags::TF_SCHED_NO
    | TF_RUNNING_PORTS;

/// A process's flag bits for a flag name `erts_trace_flag2bit` knows; the
/// port-only flags have none.
fn trace_flag_mask(name: &str) -> u32 {
    use actor_trace_flags as tf;
    match name {
        "call" => tf::TF_CALL,
        "arity" => tf::TF_ARITY,
        "return_to" => tf::TF_RETURN_TO,
        "silent" => tf::TF_SILENT,
        "scheduler_id" => tf::TF_SCHED_NO,
        "procs" => tf::TF_PROCS,
        "exiting" => tf::TF_EXITING,
        "send" => tf::TF_SEND,
        "receive" => tf::TF_RECEIVE,
        "garbage_collection" => tf::TF_GARBAGE_COLLECTION,
        "running" => tf::TF_RUNNING,
        "running_procs" => tf::TF_RUNNING_PROCS,
        "running_ports" => TF_RUNNING_PORTS,
        "set_on_spawn" => tf::TF_SET_ON_SPAWN,
        "set_on_first_spawn" => tf::TF_SET_ON_FIRST_SPAWN,
        "set_on_link" => tf::TF_SET_ON_LINK,
        "set_on_first_link" => tf::TF_SET_ON_FIRST_LINK,
        "timestamp" => tf::TF_TS_NOW,
        "monotonic_timestamp" => tf::TF_TS_MONO,
        "strict_monotonic_timestamp" => tf::TF_TS_STRICT,
        "all" => TF_ALL,
        _ => 0,
    }
}

fn eval_erlang_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    session_arg: TraceSessionArg,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    // A call parked in `await_tracees` re-runs once its tracees have all applied
    // the change, and answers the count it computed then.
    if let Some(reply) = env
        .cold_suspended
        .as_mut()
        .and_then(|c| c.process_info_reply.take())
    {
        return Ok(reply.materialize_into(env.heap));
    }
    let base = usize::from(session_arg.is_some());
    let target_w = env.regs[base];
    let how_w = env.regs[base + 1];
    let flags_w = env.regs[base + 2];
    let session = session_arg.map(|(id, _)| id);
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    // `erts_trace_flags` checks the flag list before `How`; a bad list is a
    // `badopt` (`trace`, erl_bif_trace.c).
    let Some(flag_items) = unpack_proper_list(env.heap, flags_w) else {
        return Err(raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("badopt"),
        ));
    };

    // `mask` holds a process's flags; `otp_mask` OTP's own bits, which ports keep.
    let mut mask: u32 = 0;
    let mut otp_mask: u32 = 0;
    let mut explicit_tracer: Option<RawWord> = None;
    // `{tracer, erl_tracer, State}` whose state is no process or port. Like any other tracer
    // option it is replaced by a later one in the list (`erts_trace_flags`).
    let mut inert_tracer = false;
    for item in flag_items {
        if let Some(a_id) = item.as_atom() {
            let Some(name) = atoms.resolve(a_id) else {
                return Err(raise_bif_cause(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badopt"),
                ));
            };
            let Some(bit) = flags::flag_from_atom(name.as_str()) else {
                return Err(raise_bif_cause(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badopt"),
                ));
            };
            // Timestamp kinds accumulate like every other flag; an event
            // takes the first of `timestamp`, `strict_monotonic_timestamp` and
            // `monotonic_timestamp` that is set.
            otp_mask |= bit;
            mask |= trace_flag_mask(name.as_str());
            continue;
        }
        let kv = env
            .heap
            .with_turn_read(item, |read, bw| {
                let ar = read.tuple_arity(bw)?;
                let k = read.tuple_element_1based(bw, 1)?.as_atom()?;
                let v = if ar >= 2 {
                    read.tuple_element_1based(bw, 2)?.raw()
                } else {
                    RawWord::nil()
                };
                Some((ar, k, v))
            })
            .flatten();
        let Some((ar, k_atom, v_word)) = kv else {
            return Err(raise_bif_cause(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                Some("badopt"),
            ));
        };
        match (atoms.resolve(k_atom).as_deref(), ar) {
            (Some("tracer"), 2) => {
                if v_word.as_pid().is_none() && v_word.as_port().is_none() {
                    return Err(raise_bif_cause(
                        env,
                        pc,
                        reds,
                        RawWord::atom(ATOM_BADARG),
                        Some("badopt"),
                    ));
                }
                explicit_tracer = Some(v_word);
                inert_tracer = false;
            }
            (Some("tracer"), 3) => {
                // `{tracer, Module, State}` (`erts_term_to_tracer`): `erl_tracer`'s
                // state is a process or port, any other module a tracer module.
                let state = env
                    .heap
                    .with_turn_read(item, |read, bw| {
                        read.tuple_element_1based(bw, 3).map(|e| e.raw())
                    })
                    .flatten()
                    .unwrap_or(RawWord::nil());
                let module = v_word.as_atom();
                if module == Some(atoms.intern("erl_tracer")) {
                    // `erts_term_to_tracer` accepts any state for `erl_tracer`; one that is
                    // neither a process nor a port is a tracer whose `enabled` callback
                    // never admits an event, so tracing it on changes nothing.
                    if state.as_pid().is_none() && state.as_port().is_none() {
                        inert_tracer = true;
                        explicit_tracer = None;
                    } else {
                        explicit_tracer = Some(state);
                        inert_tracer = false;
                    }
                } else if let Some(module) = module.filter(|&m| {
                    let include_dev = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
                    crate::tracer_module::is_tracer_module(atoms, include_dev, m)
                }) {
                    let state = DetachedTerm::from_owner(env.heap, state);
                    // `None`: the session was destroyed since it was looked up.
                    let Some(handle) =
                        crate::tracer_module::intern(kctx.dir, session, false, module, state)
                    else {
                        return Err(raise_beam_error(
                            env,
                            pc,
                            reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        ));
                    };
                    explicit_tracer = Some(handle);
                    inert_tracer = false;
                } else {
                    return Err(raise_bif_cause(
                        env,
                        pc,
                        reds,
                        RawWord::atom(ATOM_BADARG),
                        Some("badopt"),
                    ));
                }
            }
            _ => {
                return Err(raise_bif_cause(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("badopt"),
                ));
            }
        }
    }

    let how = if how_w == RawWord::atom(ATOM_TRUE) {
        true
    } else if how_w == RawWord::atom(ATOM_FALSE) {
        false
    } else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    if let Some(tr) = explicit_tracer
        && tr.as_pid().is_some()
        && tr != env.self_pid
        && !kctx.dir.is_alive(tr)
    {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    }

    // Turning tracing on with an inert tracer leaves every tracee as it was and counts it, once
    // `start_trace` has accepted it: the port is open and no other tracer holds the tracee.
    let inert_on = inert_tracer && how;
    // `{tracer, _}` as given: `trace/3` turned off with none leaves the new
    // process and port defaults without a tracer (`erts_change_new_p_tracing`).
    let given_tracer = explicit_tracer;
    // `trace()`: without `{tracer, _}`, a session traces to its own tracer, and a
    // tracer-less session (or the legacy one) to the caller.
    let explicit_tracer = explicit_tracer.or(session_arg.and_then(|(_, tr)| tr));
    // `start_trace`: a tracee whose active tracer differs from `{tracer, _}`
    // keeps it while that tracer is in use; otherwise the caller's tracing
    // replaces it. Returns whether `target` was traced.
    let set_trace = |env: &mut InterpTurnEnv<'_, '_>, kctx: &mut KernelTurnCtx<'_>, target| {
        let current = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tracee(session, target);
        if how
            && let Some(current) = current
            && current.flags != 0
            && (inert_on || explicit_tracer.is_some_and(|new| current.tracer != new))
            && env.code_server.is_some_and(|cs| {
                crate::tracer_module::in_use(kctx.dir, cs, atoms, current.tracer, target)
            })
        {
            return false;
        }
        if inert_on {
            return true;
        }
        let effective = explicit_tracer
            .or(current.map(|c| c.tracer))
            .unwrap_or(env.self_pid);
        kctx.dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_tracee(session, target, how, mask, effective);
        if target == env.self_pid {
            let cold = ensure_cold_state(env.cold_suspended);
            apply_trace_flags(
                kctx.gates,
                cold,
                session,
                how,
                mask,
                explicit_tracer,
                env.self_pid,
            );
        } else {
            kctx.events.push(KernelTurnEvent::SetTrace {
                target,
                session,
                how,
                mask,
                explicit_tracer,
                acknowledge: true,
            });
        }
        true
    };

    // `start_trace` on a port; `trace()` turned on defaults to the caller as tracer.
    let port_tracer = explicit_tracer.unwrap_or(env.self_pid);
    let set_port_trace = |kctx: &mut KernelTurnCtx<'_>, port| {
        if inert_on {
            // `None` for a closed port; a live tracer of this session keeps the port. A tracer pid
            // that died or tracer port that closed no longer does.
            let tracers = kctx.dir.subsystems()?.port_tracing(port)?;
            let held = tracers.iter().any(|t| {
                t.session == session
                    && t.flags != 0
                    && (t.tracer.as_pid().is_none() && t.tracer.as_port().is_none()
                        || kctx.dir.is_alive_or_open(t.tracer))
            });
            return Some(if held {
                Err(dreamvm_core_actor::port_trace::AlreadyTraced)
            } else {
                Ok(())
            });
        }
        kctx.dir
            .subsystems()
            .and_then(|s| s.set_port_tracing(port, session, how, otp_mask, port_tracer))
    };

    if target_w.as_port().is_some() {
        return match set_port_trace(kctx, target_w) {
            Some(Ok(())) => Ok(RawWord::small(1)),
            Some(Err(dreamvm_core_actor::port_trace::AlreadyTraced)) => {
                crate::beam_ops::report_emulator_log(
                    env,
                    kctx,
                    crate::beam_ops::EmulatorLogLevel::Error,
                    "** can only have one tracer per process\n",
                );
                Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ))
            }
            None => Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            )),
        };
    }

    if target_w.as_pid().is_some() {
        if target_w != env.self_pid && !kctx.dir.is_alive(target_w) {
            return Ok(RawWord::small(0));
        }
        if !set_trace(env, kctx, target_w) {
            crate::beam_ops::report_emulator_log(
                env,
                kctx,
                crate::beam_ops::EmulatorLogLevel::Error,
                "** can only have one tracer per process\n",
            );
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        let pending = u32::from(target_w != env.self_pid && !inert_on);
        return await_tracees(env, pc, reds, pending, 1);
    }

    if let Some(spec_name) = target_w.as_atom().and_then(|id| atoms.resolve(id)) {
        let spec = spec_name.as_str();
        // Which tracees a spec reaches (`trace()` in erl_bif_trace.c): processes for
        // process flags, ports for port flags, and both for modifier flags alone
        // unless the spec names one kind.
        let names_ports = matches!(spec, "ports" | "existing_ports" | "new_ports");
        let names_procs = matches!(spec, "processes" | "existing_processes" | "new_processes");
        let has_modifiers = otp_mask & flags::TRACEE_MODIFIER_FLAGS != 0;
        let mut procs = otp_mask & (flags::PROCESS_TRACEE_FLAGS & !flags::TRACEE_MODIFIER_FLAGS)
            != 0
            && !names_ports;
        let mut ports = otp_mask & (flags::PORT_TRACEE_FLAGS & !flags::TRACEE_MODIFIER_FLAGS) != 0
            && !names_procs;
        if has_modifiers {
            procs |= !names_ports;
            ports |= !names_procs;
        }
        let existing = matches!(
            spec,
            "all" | "existing" | "processes" | "existing_processes" | "ports" | "existing_ports"
        );
        let new = matches!(
            spec,
            "all" | "new" | "processes" | "new_processes" | "ports" | "new_ports"
        );
        if !existing && !new {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        let mut matches = 0i64;
        let mut pending = 0u32;
        if existing && procs {
            let pids = kctx.dir.all_live_pids();
            for &pid in &pids {
                if set_trace(env, kctx, pid) {
                    matches += 1;
                    pending += u32::from(pid != env.self_pid && !inert_on);
                }
            }
        }
        if existing && ports {
            let live = kctx
                .dir
                .subsystems()
                .map_or_else(Vec::new, |s| s.live_ports());
            for port in live {
                if let Some(Ok(())) = set_port_trace(kctx, port) {
                    matches += 1;
                }
            }
        }
        let new_ports =
            new && !inert_on && otp_mask & flags::PORT_TRACEE_FLAGS != 0 && !names_procs;
        let new_procs = new && !inert_on && mask != 0 && !names_ports;
        if new_ports || new_procs {
            let mut registry = kctx
                .dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let default_tracer = if how { Some(port_tracer) } else { given_tracer };
            if new_ports {
                registry.change_new_ports(
                    session,
                    how,
                    otp_mask & flags::PORT_TRACEE_FLAGS,
                    default_tracer,
                );
            }
            if new_procs {
                registry.change_new_procs(session, how, mask, default_tracer);
            }
            kctx.dir.monitor_flags.publish(&registry);
        }
        return await_tracees(env, pc, reds, pending, matches);
    }

    Err(raise_beam_error(
        env,
        pc,
        reds,
        ATOM_ERROR,
        RawWord::atom(ATOM_BADARG),
    ))
}

/// Answers `matches` once the `pending` other processes this `trace/3` changed
/// have applied the change. OTP changes each tracee under its lock, or with the
/// other schedulers blocked for a bulk spec, before the call returns
/// (`erts_internal_trace_4`, erl_bif_trace.c): whatever reaches a tracee after
/// the return, from any sender, sees its new flags. Until then the caller parks,
/// and each tracee acknowledges after every signal the caller sent it earlier.
fn await_tracees(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    pending: u32,
    matches: i64,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    if pending == 0 {
        return Ok(RawWord::small(matches));
    }
    ensure_cold_state(env.cold_suspended).trace_change_wait =
        Some(dreamvm_core_actor::TraceChangeWait { pending, matches });
    *env.pc = pc as u32;
    *env.reductions_left = reds;
    Err(Err(TurnOutcome {
        kind: dreamvm_core_actor::TurnKind::Trap,
        payload: crate::cluster::PROCESS_INFO_WAIT_TRAP,
    }))
}

/// A trace match-spec clause head (`db_match_set_compile` with `DCOMP_TRACE`): `'_'`,
/// a `'$N'` variable, or a list of argument patterns, proper or ending in `'_'`.
fn trace_clause_head_ok(heap: &RegionOwner, atoms: &AtomTable, clause: RawWord) -> bool {
    let Some(head) = heap
        .with_turn_read(clause, |read, bw| {
            (read.tuple_arity(bw)? == 3)
                .then(|| read.tuple_element_1based(bw, 1).map(|h| h.raw()))?
        })
        .flatten()
    else {
        return false;
    };
    let is_var_or_skip = |w: RawWord| {
        w.as_atom()
            .and_then(|a| atoms.resolve(a))
            .is_some_and(|name| {
                name == "_"
                    || name
                        .strip_prefix('$')
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
    };
    if is_var_or_skip(head) {
        return true;
    }
    let mut cur = head;
    loop {
        if cur.is_nil() {
            return true;
        }
        let Some(tail) = heap
            .with_turn_read(cur, |read, bw| read.as_cons(bw).map(|(_, t)| t.raw()))
            .flatten()
        else {
            return cur.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("_");
        };
        cur = tail;
    }
}

fn is_event_atom(env: &InterpTurnEnv<'_, '_>, w: RawWord) -> bool {
    env.atoms.is_some_and(|a| {
        w.as_atom()
            .is_some_and(|id| id == a.intern("send") || id == a.intern("receive"))
    })
}

fn raise_session_badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: usize,
) -> Result<usize, TurnOutcome> {
    let args = [env.regs[0], env.regs[1], env.regs[2], env.regs[3]];
    let atoms = env.atoms;
    crate::beam_ops::raise_bif_error_with_info(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        atoms.map_or(0, |a| a.intern("erts_internal")),
        atoms.map_or(0, |a| a.intern(fname)),
        &args[..arity],
        Some("erl_erts_errors"),
        Some("session"),
    )
}

/// `trace_pattern(send | 'receive', Pattern, Flags)` for one session
/// (`stage_trace_event_pattern`): `false` turns the event class off, `[]` and `true` on
/// unconditionally, and a match spec on with that spec. Flags may not select a
/// breakpoint (`local`, `meta`, `call_*`) or `global`. Answers `1`.
#[allow(clippy::too_many_arguments)]
fn eval_event_pattern(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    session: Option<i64>,
    event: RawWord,
    pattern: RawWord,
    flags_w: RawWord,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    // The entry point's own arguments: a dynamic session's handle leads them.
    let arity = 3 + usize::from(session.is_some());
    let fail = |env: &mut InterpTurnEnv<'_, '_>, cause: &str| {
        let args = env.regs[..arity].to_vec();
        Err(crate::beam_ops::raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            atoms.intern("erts_internal"),
            atoms.intern("trace_pattern"),
            &args,
            Some("erl_erts_errors"),
            Some(cause),
        ))
    };
    match unpack_proper_list(env.heap, flags_w) {
        Some(items) if items.is_empty() => {}
        _ => return fail(env, "badopt"),
    }
    let new_pattern = if pattern == RawWord::atom(ATOM_FALSE) {
        dreamvm_core_actor::trace_registry::EventPattern::Off
    } else if pattern.is_nil() || pattern == RawWord::atom(ATOM_TRUE) {
        dreamvm_core_actor::trace_registry::EventPattern::On
    } else {
        let heads_ok = unpack_proper_list(env.heap, pattern).is_some_and(|clauses| {
            clauses
                .iter()
                .all(|&clause| trace_clause_head_ok(env.heap, atoms, clause))
        });
        let permissions = if event.as_atom() == Some(atoms.intern("receive")) {
            Permissions::RECEIVE
        } else {
            Permissions::SEND
        };
        let compiled = env.heap.with_heap_mut(|h| {
            CompiledTraceMatchSpec::compile_from_heap(h, atoms, pattern, permissions)
        });
        if let Some((Err(HeapErr::SystemLimit), _)) = compiled {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(atoms.intern("system_limit")),
            ));
        }
        let (true, Some((Ok(compiled), _))) = (heads_ok, compiled) else {
            return fail(env, "match_spec");
        };
        dreamvm_core_actor::trace_registry::EventPattern::MatchSpec(
            dreamvm_core_actor::trace_registry::EventMatchSpec {
                source: DetachedTerm::from_owner(env.heap, pattern),
                compiled: Arc::new(compiled),
            },
        )
    };
    let receive = event.as_atom() == Some(atoms.intern("receive"));
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let events = match session {
        None => Some(&mut registry.legacy_events),
        Some(id) => registry
            .sessions
            .iter_mut()
            .find(|s| s.weak_id == id)
            .map(|s| &mut s.events),
    };
    let Some(events) = events else {
        // Destroyed since the handle was looked up: the handle is no longer valid.
        drop(registry);
        return Err(raise_session_badarg(env, pc, reds, "trace_pattern", arity));
    };
    if receive {
        events.receive = new_pattern;
    } else {
        events.send = new_pattern;
    }
    Ok(RawWord::small(1))
}

/// `trace_info(send | 'receive', match_spec)` (`trace_info_event`): `{match_spec,
/// true | false | MatchSpec}`; any other item is `badarg`.
fn eval_event_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    session: Option<i64>,
    event: RawWord,
    item: RawWord,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let match_spec_a = atoms.intern("match_spec");
    if item.as_atom() != Some(match_spec_a) {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    }
    let receive = event.as_atom() == Some(atoms.intern("receive"));
    let pattern = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .event_pattern(session, receive);
    let value = match pattern {
        dreamvm_core_actor::trace_registry::EventPattern::On => RawWord::atom(ATOM_TRUE),
        dreamvm_core_actor::trace_registry::EventPattern::Off => RawWord::atom(ATOM_FALSE),
        dreamvm_core_actor::trace_registry::EventPattern::MatchSpec(ms) => {
            ms.source.materialize_into(env.heap)
        }
    };
    Ok(alloc_tuple_gc(env, &[RawWord::atom(match_spec_a), value]))
}

/// `erts_internal:trace/4` (`erts_internal_trace_4`): `erlang:trace/3` within a live
/// dynamic session, failing `badarg` with cause `session` for any other handle.
fn eval_session_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let handle = env.regs[0];
    let session = crate::system_trace::lookup_session(env, kctx, handle);
    let Some((weak_id, tracer)) = session else {
        let args = [env.regs[0], env.regs[1], env.regs[2], env.regs[3]];
        let atoms = env.atoms;
        return Err(crate::beam_ops::raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            atoms.map_or(0, |a| a.intern("erts_internal")),
            atoms.map_or(0, |a| a.intern("trace")),
            &args,
            Some("erl_erts_errors"),
            Some("session"),
        ));
    };
    eval_erlang_trace(env, kctx, pc, reds, Some((weak_id, tracer)))
}

/// `erts_internal:trace_pattern/3,4` for `session` (the legacy session for
/// `None`, else a dynamic session's weak id and its tracer). `args` are the
/// call's `MFA`, `MatchSpec` and flag list (`[]` for `erlang:trace_pattern/2`).
/// Follows `trace_pattern` (erl_bif_trace.c): the flag list, then the match
/// specification, then the `MFA` are checked, and the change applies to every
/// matched function (`erts_set_trace_pattern`).
fn eval_trace_pattern(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    pc: usize,
    reds: u32,
    session: Option<(i64, Option<RawWord>)>,
    args: [RawWord; 3],
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let [mfa_w, ms_w, flags_w] = args;
    let (Some(cs), Some(atoms)) = (env.code_server, env.atoms) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let atom_named = |w: RawWord| w.as_atom().and_then(|id| atoms.resolve(id));

    let mut classes = BreakClasses::default();
    let mut is_global = false;
    let mut meta_tracer = RawWord::nil();
    let Some(flags) = unpack_proper_list(env.heap, flags_w) else {
        return Err(raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("badopt"),
        ));
    };
    for fl in flags {
        // Only the legacy session, which has no tracer of its own, takes a
        // `{meta, Tracer}` or `{meta, TracerModule, TracerState}` flag.
        let ok = if session.is_none() && fl.as_atom().is_none() && fl.is_direct_ptr() {
            match meta_tracer_of(env, dir, session.map(|(id, _)| id), atoms, fl) {
                Some(tracer) => {
                    meta_tracer = tracer;
                    classes.meta = true;
                    true
                }
                None => false,
            }
        } else {
            match atom_named(fl).as_deref() {
                Some("local") if !is_global => {
                    classes.local = true;
                    true
                }
                Some("meta") if !is_global => {
                    classes.meta = true;
                    if meta_tracer.is_nil() {
                        meta_tracer = match session {
                            None => env.self_pid,
                            Some((_, tracer)) => tracer.unwrap_or(RawWord::nil()),
                        };
                    }
                    true
                }
                Some("global") if !classes.any() => {
                    is_global = true;
                    true
                }
                Some("call_count") if !is_global => {
                    classes.call_count = true;
                    true
                }
                Some("call_time") if !is_global => {
                    classes.call_time = true;
                    true
                }
                Some("call_memory") if !is_global => {
                    classes.call_memory = true;
                    true
                }
                _ => false,
            }
        };
        if !ok {
            return Err(raise_bif_cause(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                Some("badopt"),
            ));
        }
    }

    // The match specification: `[]` means `true`. The pattern keeps its source
    // for `trace_info(MFA, match_spec)`.
    let (op, spec) = match atom_named(ms_w).as_deref() {
        Some("false") => (BreakOp::Clear, None),
        Some("true") => (BreakOp::Set, None),
        Some("restart") => (BreakOp::Restart, None),
        Some("pause") => (BreakOp::Pause, None),
        _ if ms_w.is_nil() => (BreakOp::Set, None),
        _ => {
            let compiled = env.heap.with_heap_mut(|h| {
                let spec =
                    CompiledTraceMatchSpec::compile_from_heap(h, atoms, ms_w, Permissions::CALL)?;
                Ok::<_, dreamvm_core_heap::HeapErr>((spec, DetachedRow::from_heap_mut(h, ms_w)?))
            });
            if let Some((Err(dreamvm_core_heap::HeapErr::SystemLimit), _)) = compiled {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(atoms.intern("system_limit")),
                ));
            }
            let Some((Ok((compiled, source)), ov)) = compiled else {
                return Err(raise_bif_cause(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    Some("match_spec"),
                ));
            };
            if let Some(ov_ref) = ov {
                gc_turn_roots(env, Some(&ov_ref), 0);
            }
            let spec = TraceMatch {
                compiled: Arc::new(compiled),
                source: Some(Arc::new(source)),
            };
            (BreakOp::Set, Some(spec))
        }
    };
    // A match specification needs a call or meta trace beside the profiles.
    if spec.is_some()
        && !classes.local
        && !classes.meta
        && (classes.call_count || classes.call_time || classes.call_memory)
    {
        return Err(raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("call_count"),
        ));
    }

    // `on_load` stores the request for the code loaded later and matches
    // nothing now (`change_on_load_trace_pattern`).
    if atom_named(mfa_w).as_deref() == Some("on_load") {
        cs.change_on_load_request(session.map(|(id, _)| id), op, classes, spec, meta_tracer);
        return Ok(RawWord::small(0));
    }
    // `{M, F, A}` names a function, or with trailing `'_'` all of a module's or
    // all loaded functions; the arity may be any small integer.
    let parsed_mfa = env
        .heap
        .with_turn_read(mfa_w, |read, bw| {
            if read.tuple_arity(bw)? != 3 {
                return None;
            }
            let m_w = read.tuple_element_1based(bw, 1)?.raw();
            let f_w = read.tuple_element_1based(bw, 2)?.raw();
            let a_w = read.tuple_element_1based(bw, 3)?.raw();
            let (m_atom, f_atom) = (m_w.as_atom()?, f_w.as_atom()?);
            let wild = |w: RawWord| {
                w.as_atom()
                    .is_some_and(|a| atoms.resolve(a).as_deref() == Some("_"))
            };
            let arity = match otp_small(a_w) {
                Some(n) => Some(n),
                None if wild(a_w) => None,
                None => return None,
            };
            match (wild(m_w), wild(f_w), arity) {
                (false, false, Some(n)) => Some((Some(m_atom), Some(f_atom), Some(n))),
                (false, false, None) => Some((Some(m_atom), Some(f_atom), None)),
                (false, true, None) => Some((Some(m_atom), None, None)),
                (true, true, None) => Some((None, None, None)),
                _ => None,
            }
        })
        .flatten();
    // `send` and `'receive'` take their own path; any other atom is no event.
    let Some((mod_pat, fun_pat, arity_pat)) = parsed_mfa else {
        // Past the match specification OTP's cause is `none`.
        return Err(raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            Some("none"),
        ));
    };
    let arity_pat = match arity_pat.map(u8::try_from) {
        None => None,
        Some(Ok(a)) => Some(a),
        // No function has that arity.
        Some(Err(_)) => return Ok(RawWord::small(0)),
    };

    let change = BreakpointChange {
        session: session.map(|(id, _)| id),
        op,
        classes,
        spec: spec.unwrap_or_else(TraceMatch::always),
        meta_tracer,
    };
    let matched = cs.set_breakpoints(&change, mod_pat, fun_pat, arity_pat);
    Ok(RawWord::small(matched as i64))
}

/// The tracer of a `{meta, Tracer}` or `{meta, erl_tracer, TracerState}` flag
/// (`erts_term_to_tracer(am_meta, _)`, erl_trace.c), or `None` for any other
/// term. `erl_tracer` is the only tracer module.
fn meta_tracer_of(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    session: Option<i64>,
    atoms: &AtomTable,
    flag: RawWord,
) -> Option<RawWord> {
    let meta = atoms.intern("meta");
    let erl_tracer = atoms.intern("erl_tracer");
    let parts = env
        .heap
        .with_turn_read(flag, |read, bw| {
            if read.tuple_element_1based(bw, 1)?.as_atom()? != meta {
                return None;
            }
            let arity = read.tuple_arity(bw)?;
            let second = read.tuple_element_1based(bw, 2)?.raw();
            let third = (arity == 3)
                .then(|| read.tuple_element_1based(bw, 3).map(|e| e.raw()))
                .flatten();
            Some((arity, second, third))
        })
        .flatten()?;
    let local = |w: RawWord| w.as_pid().is_some() || w.as_port().is_some();
    match parts {
        (2, tracer, _) => Some(tracer).filter(|&w| local(w)),
        // `trace_info(MFA, meta)` reads the state back as given, and
        // `erl_tracer:enabled/3` removes one that is no live local process or
        // port at its first event. A compound state is kept as removed already.
        (3, module, Some(state)) if module.as_atom() == Some(erl_tracer) => {
            Some(if state.is_direct_ptr() {
                RawWord::nil()
            } else {
                state
            })
        }
        (3, module, Some(state)) => {
            let include_dev = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
            let module = module
                .as_atom()
                .filter(|&m| crate::tracer_module::is_tracer_module(atoms, include_dev, m))?;
            let state = DetachedTerm::from_owner(env.heap, state);
            crate::tracer_module::intern(dir, session, true, module, state)
        }
        _ => None,
    }
}

/// `erlang:match_spec_test(Against, Spec, Type)`: lints the spec with OTP's messages and
/// runs it once. The matching itself lives in `dreamvm_core_bif::match_spec`; this hands it
/// the calling process (pid, node, sequential trace token) and folds the allocations the
/// run made into the heap.
fn eval_match_spec_test(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    use dreamvm_core_bif::match_spec::{MatchSpecTestError, ProcessView, match_spec_test};
    use std::io::Write as _;

    let (against, spec, kind) = (env.regs[0], env.regs[1], env.regs[2]);
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let node_atom = Some(kctx.dir.local_node_atom())
        .filter(|&a| a != 0)
        .unwrap_or_else(|| atoms.intern("nonode@nohost"));
    let _ = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    let seq_token = env
        .cold_suspended
        .as_ref()
        .and_then(|c| c.seq_token)
        .map(|t| dreamvm_core_heap::match_spec::SeqToken {
            label: t.label,
            last_count: t.lastcnt as i64,
            serial: t.serial as i64,
            flags: [
                (SEQ_SEND, "send"),
                (SEQ_RECEIVE, "receive"),
                (SEQ_PRINT, "print"),
                (SEQ_TIMESTAMP, "timestamp"),
                (SEQ_STRICT_MON_TS, "strict_monotonic_timestamp"),
                (SEQ_MON_TS, "monotonic_timestamp"),
            ]
            .into_iter()
            .filter(|&(bit, _)| t.flags & bit != 0)
            .map(|(_, name)| name)
            .collect(),
        });
    let code_server = env.code_server;
    let node_in_slot = |slot: u32| -> Option<u32> {
        let (name, _) = code_server?
            .nodes
            .resolve(dreamvm_core_word::NodeSlot(slot))?;
        Some(atoms.intern(&name))
    };
    let display = |text: &[u8]| {
        let _ = std::io::stdout().write_all(text);
    };
    let process_dump = (kind.as_atom() == atoms.lookup("trace")
        && atoms.lookup("process_dump").is_some())
    .then(|| {
        crate::backtrace::render_backtrace(
            &crate::backtrace::StackView {
                module: env.module,
                pc: pc as u32,
                call_frames: &env.call_frames[..],
                saved_words: &env.saved_words[..],
            },
            env.code_server,
            env.heap,
            atoms,
        )
        .into_bytes()
    });
    let view = ProcessView {
        self_pid: env.self_pid,
        node_atom,
        node_in_slot: &node_in_slot,
        seq_token,
        display: &display,
        process_dump: process_dump.as_deref(),
    };
    let sys_limit = RawWord::atom(atoms.intern("system_limit"));
    let notsup = RawWord::atom(atoms.intern("notsup"));
    let Some((res, overflow)) = env
        .heap
        .with_heap_mut(|h| match_spec_test(h, atoms, &view, against, spec, kind))
    else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let folded = overflow.is_some();
    if let Some(ov) = overflow {
        if let Ok(word) = &res {
            env.saved_words.push(*word);
        }
        gc_turn_roots(env, Some(&ov), 0);
    }
    match res {
        Ok(word) => Ok(if folded {
            env.saved_words.pop().unwrap_or(word)
        } else {
            word
        }),
        Err(error) => {
            let reason = match error {
                MatchSpecTestError::BadArg => RawWord::atom(ATOM_BADARG),
                MatchSpecTestError::SystemLimit => sys_limit,
                MatchSpecTestError::Unsupported(_) => notsup,
            };
            Err(raise_beam_error(env, pc, reds, ATOM_ERROR, reason))
        }
    }
}

/// The running process's own `flags` or `tracer` for `session`, as
/// `trace_info_pid` reports them: no flags and `[]` for an untraced process.
pub(crate) fn own_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
    session: Option<i64>,
    item: &str,
) -> RawWord {
    let (tflags, tracer) = env
        .cold_suspended
        .as_ref()
        .and_then(|c| session_entry(c, session))
        .unwrap_or((0, RawWord::nil()));
    if item == "tracer" {
        return tracer_term(env, dir, tracer);
    }
    trace_flag_list(env, atoms, tflags)
}

/// A tracer as `trace_info` reads it back: a process or port, or a tracer
/// module's `{Module, State}` (`erts_tracer_to_term`).
fn tracer_term(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    tracer: RawWord,
) -> RawWord {
    if !dreamvm_core_actor::trace_registry::is_module_tracer(tracer) {
        return tracer;
    }
    match crate::tracer_module::tracer_term(dir, env.heap, tracer) {
        Some((module, state)) => alloc_tuple_gc(env, &[RawWord::atom(module), state]),
        None => RawWord::nil(),
    }
}

/// `tflags` as the list `trace_info(_, flags)` returns.
fn trace_flag_list(env: &mut InterpTurnEnv<'_, '_>, atoms: &AtomTable, tflags: u32) -> RawWord {
    // `trace_info_pid` conses `ERTS_TFLAG__` in `erl_bif_trace.c` order, so the
    // list reads back in the reverse of that order.
    let pairs = [
        (TF_RUNNING_PORTS, "running_ports"),
        (actor_trace_flags::TF_RUNNING_PROCS, "running_procs"),
        (actor_trace_flags::TF_SCHED_NO, "scheduler_id"),
        (actor_trace_flags::TF_SILENT, "silent"),
        (actor_trace_flags::TF_RETURN_TO, "return_to"),
        (actor_trace_flags::TF_ARITY, "arity"),
        (
            actor_trace_flags::TF_GARBAGE_COLLECTION,
            "garbage_collection",
        ),
        (actor_trace_flags::TF_EXITING, "exiting"),
        (actor_trace_flags::TF_RUNNING, "running"),
        (actor_trace_flags::TF_SET_ON_FIRST_LINK, "set_on_first_link"),
        (actor_trace_flags::TF_SET_ON_LINK, "set_on_link"),
        (
            actor_trace_flags::TF_SET_ON_FIRST_SPAWN,
            "set_on_first_spawn",
        ),
        (actor_trace_flags::TF_PROCS, "procs"),
        (actor_trace_flags::TF_CALL, "call"),
        (actor_trace_flags::TF_SET_ON_SPAWN, "set_on_spawn"),
        (actor_trace_flags::TF_RECEIVE, "receive"),
        (actor_trace_flags::TF_SEND, "send"),
        (actor_trace_flags::TF_TS_MONO, "monotonic_timestamp"),
        (
            actor_trace_flags::TF_TS_STRICT,
            "strict_monotonic_timestamp",
        ),
        (actor_trace_flags::TF_TS_NOW, "timestamp"),
    ];
    let mut list = RawWord::nil();
    for &(bit, fname) in pairs.iter().rev() {
        if (tflags & bit) != 0 {
            let fa = RawWord::atom(atoms.intern(fname));
            list = alloc_cons_gc(env, fa, list);
        }
    }
    list
}

/// A process's answer to another's `trace_info(Pid, Item)`: the request is
/// `{Item, Session | undefined}`.
pub(crate) fn answer_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    ask: RawWord,
) -> Option<RawWord> {
    let atoms = env.atoms?;
    let [item, session_w] = crate::cluster::tuple2_elements(env.heap, ask)?;
    let item_name = atoms.resolve(item.as_atom()?)?;
    if item_name == "session" {
        return Some(own_sessions(env, dir, atoms));
    }
    let session = session_w.as_small();
    Some(own_trace_info(env, dir, atoms, session, &item_name))
}

/// A session's weak reference `{Name, WeakId}`, `{legacy, default}` for the
/// legacy one (`erts_make_trace_session_weak_ref`).
fn session_weak_ref(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    name_atom: Option<u32>,
    weak_id: Option<i64>,
) -> RawWord {
    let (name, id) = match weak_id {
        None => (
            atoms.intern("legacy"),
            RawWord::atom(atoms.intern("default")),
        ),
        Some(id) => (name_atom.unwrap_or(0), RawWord::small(id)),
    };
    alloc_tuple_gc(env, &[RawWord::atom(name), id])
}

/// Builds the BEAM list of weak-reference tuples from an already-snapshotted
/// slice of `(name_atom, weak_id)` pairs (preserving order).
fn render_session_list(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    sessions: &[(Option<u32>, Option<i64>)],
) -> RawWord {
    let mut list = RawWord::nil();
    for &(name, session) in sessions.iter().rev() {
        if session.is_some() && name.is_none() {
            // A session destroyed since the id snapshot no longer renders:
            // without a live name its row would encode an invalid atom.
            continue;
        }
        env.saved_words.push(list);
        let weak = session_weak_ref(env, atoms, name, session);
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, weak, tail);
    }
    list
}

/// The list of `sessions`' weak references, in order.
fn session_list(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
    sessions: &[Option<i64>],
) -> RawWord {
    let pairs: Vec<(Option<u32>, Option<i64>)> = {
        let registry = dir.trace_registry.lock().unwrap_or_else(|e| e.into_inner());
        sessions
            .iter()
            .map(|&s| {
                let name = s.and_then(|id| {
                    registry
                        .sessions
                        .iter()
                        .find(|t| t.weak_id == id)
                        .map(|t| t.name_atom)
                });
                (name, s)
            })
            .collect()
    };
    render_session_list(env, atoms, &pairs)
}

/// The sessions tracing the running process, oldest tracer entry first
/// (`build_trace_sessions_term` over its newest-first tracer refs).
fn own_sessions(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
) -> RawWord {
    let mut sessions: Vec<Option<i64>> = env
        .cold_suspended
        .as_deref()
        .map(|c| {
            dreamvm_core_actor::tracer_entries(c, u32::MAX)
                .map(|(s, _, _)| s)
                .collect()
        })
        .unwrap_or_default();
    sessions.reverse();
    session_list(env, dir, atoms, &sessions)
}

/// `erts_internal:trace_info(any, What, session)` (`trace:session_info/1`):
/// the sessions tracing `What`, as `trace_info` answers without a session
/// (`trace_info_sessions`, `trace_info_pid` and `trace_info_func_sessions`,
/// erl_bif_trace.c).
fn eval_session_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    what: RawWord,
    key: RawWord,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let is_session_key = key == RawWord::atom(atoms.intern("session"));
    let badarg = |env: &mut InterpTurnEnv<'_, '_>| {
        Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ))
    };
    let answer =
        |env: &mut InterpTurnEnv<'_, '_>, list: RawWord| Ok(alloc_tuple_gc(env, &[key, list]));
    if let Some((weak_id, _)) = crate::system_trace::lookup_session(env, kctx, what) {
        if !is_session_key {
            return badarg(env);
        }
        let (max_queue, dropped) = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_budget(weak_id)
            .unwrap_or((None, 0));
        let max_q_w = match max_queue {
            Some(n) => crate::beam_ops::alloc_i64_gc(env, i64::try_from(n).unwrap_or(i64::MAX)),
            None => RawWord::atom(atoms.intern("infinity")),
        };
        // A general integer may come back boxed: rooted across the dropped
        // readback allocation, which can collect.
        env.saved_words.push(max_q_w);
        let dropped_w =
            crate::beam_ops::alloc_i64_gc(env, i64::try_from(dropped).unwrap_or(i64::MAX));
        let max_q_w = env.saved_words.pop().unwrap_or(max_q_w);
        let info_list = alloc_keyed_list(
            env,
            atoms,
            &[("dropped", dropped_w), ("max_queue", max_q_w)],
        );
        return answer(env, info_list);
    }
    if let Some(name) = what.as_atom().and_then(|a| atoms.resolve(a)) {
        if !is_session_key {
            return badarg(env);
        }
        // The legacy session first, then the newest down to the oldest, consed
        // into a list that reads oldest first, legacy last. Capture `(name_atom,
        // weak_id)` together under one registry lock so concurrent session
        // churn cannot drop a live entry before allocation.
        let sessions: Option<Vec<(Option<u32>, Option<i64>)>> = {
            let registry = kctx
                .dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let all = registry
                .sessions
                .iter()
                .map(|s| (Some(s.name_atom), Some(s.weak_id)))
                .chain(core::iter::once((None, None)));
            let on_load = |s: Option<i64>| {
                env.code_server
                    .is_some_and(|cs| cs.on_load_request(s).is_on)
            };
            let new_procs = |s: Option<i64>| {
                registry
                    .new_procs
                    .iter()
                    .any(|t| t.session == s && t.flags != 0)
            };
            match name.as_str() {
                "any" => Some(all.collect()),
                "on_load" => Some(all.filter(|&(_, s)| on_load(s)).collect()),
                "send" => Some(all.filter(|&(_, s)| registry.send_tracing_on(s)).collect()),
                "receive" => Some(
                    all.filter(|&(_, s)| registry.event_pattern(s, true).is_on())
                        .collect(),
                ),
                "new" | "new_processes" => Some(all.filter(|&(_, s)| new_procs(s)).collect()),
                "new_ports" => Some(
                    all.filter(|&(_, s)| registry.new_ports_of(s).is_some_and(|t| t.flags != 0))
                        .collect(),
                ),
                _ => None,
            }
        };
        let Some(sessions) = sessions else {
            return Err(raise_bif_cause(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                Some("badopt"),
            ));
        };
        let list = render_session_list(env, atoms, &sessions);
        return answer(env, list);
    }
    if what.as_pid().is_some() {
        if !is_session_key {
            return badarg(env);
        }
        if what == env.self_pid {
            let list = own_sessions(env, kctx.dir, atoms);
            return answer(env, list);
        }
        // The outstanding readback's completion settles first: a stored
        // answer leaves the shared slot only with its own request, even
        // when the target has since exited.
        if let Some(reply) = env
            .cold_suspended
            .as_mut()
            .and_then(|c| c.process_info_reply.take())
        {
            let reply_w = reply.materialize_into(env.heap);
            return match crate::cluster::tuple2_elements(env.heap, reply_w) {
                Some([_, list]) => answer(env, list),
                None if reply_w == RawWord::atom(ATOM_UNDEFINED) => Ok(reply_w),
                None => answer(env, RawWord::nil()),
            };
        }
        if !kctx.dir.is_alive(what) {
            return Ok(RawWord::atom(ATOM_UNDEFINED));
        }
        let ask = alloc_tuple_gc(env, &[key, RawWord::atom(atoms.intern("any"))]);
        let items = DetachedTerm::from_owner(env.heap, ask);
        return Err(crate::cluster::park_on_target_answer(
            env,
            kctx,
            pc,
            reds,
            what,
            items,
            crate::cluster::TRACE_INFO_ASK,
        ));
    }
    if what.as_port().is_some() {
        let Some(tracers) = kctx.dir.subsystems().and_then(|s| s.port_tracing(what)) else {
            return Ok(RawWord::atom(ATOM_UNDEFINED));
        };
        if !is_session_key {
            return badarg(env);
        }
        let sessions: Vec<Option<i64>> = tracers
            .iter()
            .filter(|t| is_module_tracer(t.tracer) || kctx.dir.is_alive_or_open(t.tracer))
            .map(|t| t.session)
            .collect();
        let list = session_list(env, kctx.dir, atoms, &sessions);
        return answer(env, list);
    }
    if what.tag() == TAG_TUPLE || what == RawWord::EMPTY_TUPLE {
        let mfa = env
            .heap
            .with_turn_read(what, |read, bw| {
                if read.tuple_arity(bw)? != 3 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.as_atom()?,
                    read.tuple_element_1based(bw, 2)?.as_atom()?,
                    read.tuple_element_1based(bw, 3)?.raw().as_small()?,
                ))
            })
            .flatten();
        let (Some((m, f, a)), true) = (mfa, is_session_key) else {
            return badarg(env);
        };
        let Some(per_session) = u8::try_from(a)
            .ok()
            .and_then(|a| env.code_server?.function_breakpoints(m, f, a))
        else {
            return answer(env, RawWord::atom(ATOM_UNDEFINED));
        };
        // Local breakpoints first, then the export entry's `global` ones, each
        // oldest first (`function_traced_by_sessions`).
        let mut sessions: Vec<Option<i64>> = Vec::new();
        for global in [false, true] {
            sessions.extend(per_session.iter().rev().filter_map(|bp| {
                let has = if global {
                    bp.global.is_some()
                } else {
                    bp.local.is_some()
                        || bp.meta.is_some()
                        || bp.call_count.is_some()
                        || bp.call_time.is_some()
                        || bp.call_memory.is_some()
                        || bp.debug
                };
                has.then_some(bp.session)
            }));
        }
        let list = session_list(env, kctx.dir, atoms, &sessions);
        return answer(env, list);
    }
    Err(raise_bif_cause(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        Some("badopt"),
    ))
}

/// The list `[{Key, Value}, ...]` of `rows` in order, keeping every value
/// rooted while it is built.
fn alloc_keyed_list(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    rows: &[(&str, RawWord)],
) -> RawWord {
    let base = env.saved_words.len();
    env.saved_words.extend(rows.iter().map(|&(_, value)| value));
    let mut list = RawWord::nil();
    for (i, &(key, _)) in rows.iter().enumerate().rev() {
        env.saved_words.push(list);
        let value = env.saved_words[base + i];
        let row = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern(key)), value]);
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, row, tail);
    }
    env.saved_words.truncate(base);
    list
}

/// A copy of `source` on the process heap.
fn materialize_row(env: &mut InterpTurnEnv<'_, '_>, source: &DetachedRow) -> RawWord {
    let Some((word, ov)) = env
        .heap
        .with_heap_mut(|h| source.copy_to_heap(h, source.root))
    else {
        return RawWord::nil();
    };
    let Some(ov_ref) = ov else {
        return word;
    };
    env.saved_words.push(word);
    gc_turn_roots(env, Some(&ov_ref), 8);
    env.saved_words.pop().unwrap_or(RawWord::nil())
}

/// A call or meta trace's match specification as `trace_info/2` reads it back:
/// the source, or `[]` for the unconditional pattern.
fn match_spec_term(env: &mut InterpTurnEnv<'_, '_>, spec: &TraceMatch) -> RawWord {
    match spec.source.as_deref() {
        Some(source) => materialize_row(env, source),
        None => RawWord::nil(),
    }
}

/// A `call_time` (`[{Pid, Calls, Secs, MicroSecs}]`) or `call_memory`
/// (`[{Pid, Calls, Words}]`) profile as `trace_info/2` reads it back
/// (`erts_build_timem_info`, beam_bp.c).
fn profile_term(
    env: &mut InterpTurnEnv<'_, '_>,
    profile: &dreamvm_core_code::breakpoints::CallProfile,
    memory: bool,
) -> RawWord {
    let mut list = RawWord::nil();
    for e in profile.entries().into_iter().rev() {
        let base = env.saved_words.len();
        env.saved_words.push(list);
        env.saved_words.push(e.pid);
        let calls = crate::beam_ops::alloc_u64_gc(env, e.calls);
        env.saved_words.push(calls);
        let row = if memory {
            let words = crate::beam_ops::alloc_u64_gc(env, e.total);
            let pid = env.saved_words[base + 1];
            let calls = env.saved_words[base + 2];
            alloc_tuple_gc(env, &[pid, calls, words])
        } else {
            let us = e.total / 1_000;
            let (secs, micros) = (us / 1_000_000, us % 1_000_000);
            let secs_w = crate::beam_ops::alloc_u64_gc(env, secs);
            let pid = env.saved_words[base + 1];
            let calls = env.saved_words[base + 2];
            alloc_tuple_gc(env, &[pid, calls, secs_w, RawWord::small(micros as i64)])
        };
        let tail = env.saved_words[base];
        env.saved_words.truncate(base);
        list = alloc_cons_gc(env, row, tail);
    }
    list
}

/// `item` of a session's on-load request (`trace_info_on_load`,
/// erl_bif_trace.c), or `None` for an unknown item. With the request off,
/// every item, known or not, reads `false`; `all` lists five items, without
/// `call_time` and `call_memory`.
fn on_load_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
    request: &dreamvm_core_code::breakpoints::OnLoadRequest,
    item: &str,
) -> Option<RawWord> {
    let false_w = RawWord::atom(ATOM_FALSE);
    if !request.is_on {
        return Some(false_w);
    }
    let classes = request.classes;
    let breakpoint = classes.any();
    let traced = if !breakpoint {
        RawWord::atom(atoms.intern("global"))
    } else if classes.local {
        RawWord::atom(atoms.intern("local"))
    } else {
        false_w
    };
    let source = |env: &mut InterpTurnEnv<'_, '_>, spec: &Option<TraceMatch>| match spec {
        Some(spec) => match_spec_term(env, spec),
        None => RawWord::nil(),
    };
    // A custom module tracer rides as a registry handle; `trace_info` reads
    // the `{Module, State}` pair back (`erts_tracer_to_term`) only for items
    // that return it, keeping other items allocation-free and keeping `all`'s
    // earlier allocations rooted across the readback.
    let meta_term = |env: &mut InterpTurnEnv<'_, '_>| {
        if classes.meta && !request.meta_tracer.is_nil() {
            tracer_term(env, dir, request.meta_tracer)
        } else {
            false_w
        }
    };
    let flag = |on: bool| bool_word(on);
    Some(match item {
        "traced" => traced,
        "match_spec" if !breakpoint || classes.local => source(env, &request.spec),
        "match_spec" => false_w,
        "meta" => meta_term(env),
        "meta_match_spec" if classes.meta => source(env, &request.meta_spec),
        "meta_match_spec" => false_w,
        "call_count" => flag(classes.call_count),
        "call_time" => flag(classes.call_time),
        "call_memory" => flag(classes.call_memory),
        "all" => {
            let base = env.saved_words.len();
            let match_spec = match &request.spec {
                Some(spec) => match_spec_term(env, spec),
                None if classes.local || !breakpoint => RawWord::nil(),
                None => false_w,
            };
            env.saved_words.push(match_spec);
            let meta_ms = match &request.meta_spec {
                Some(spec) => match_spec_term(env, spec),
                None if classes.meta => RawWord::nil(),
                None => false_w,
            };
            env.saved_words.push(meta_ms);
            let meta = meta_term(env);
            let match_spec = env.saved_words[base];
            let meta_ms = env.saved_words[base + 1];
            env.saved_words.truncate(base);
            alloc_keyed_list(
                env,
                atoms,
                &[
                    ("traced", traced),
                    ("match_spec", match_spec),
                    ("meta", meta),
                    ("meta_match_spec", meta_ms),
                    ("call_count", flag(classes.call_count)),
                ],
            )
        }
        _ => return None,
    })
}

/// `item` of a function with `session`'s breakpoint `bp`, following
/// `trace_info_func_epilogue` (erl_bif_trace.c): `false` for a function without
/// the asked for kind; a `global` call trace excludes every breakpoint class
/// (`function_is_traced`).
fn function_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
    bp: Option<&dreamvm_core_code::breakpoints::SessionBreakpoint>,
    item: &str,
) -> RawWord {
    let false_w = RawWord::atom(ATOM_FALSE);
    let Some(bp) = bp else {
        return false_w;
    };
    let call = bp
        .global
        .as_ref()
        .map(|s| (s, false))
        .or(bp.local.as_ref().map(|s| (s, true)));
    let (meta, count, time, memory) = if bp.global.is_some() {
        (None, None, None, None)
    } else {
        (
            bp.meta.as_ref(),
            bp.call_count.as_ref(),
            bp.call_time.as_ref(),
            bp.call_memory.as_ref(),
        )
    };
    let traced = |kind: Option<(&TraceMatch, bool)>| match kind {
        Some((_, true)) => RawWord::atom(atoms.intern("local")),
        Some((_, false)) => RawWord::atom(atoms.intern("global")),
        None => false_w,
    };
    match item {
        "traced" => traced(call),
        "match_spec" => call.map_or(false_w, |(spec, _)| match_spec_term(env, spec)),
        // An `erl_tracer` tracer reads back as its state; one that has gone as
        // `[]`, for backward compatibility.
        "meta" => match meta {
            Some(m) => match m.tracer() {
                Some(tracer) => tracer_term(env, dir, tracer),
                None => RawWord::nil(),
            },
            None => false_w,
        },
        "meta_match_spec" => meta.map_or(false_w, |m| match_spec_term(env, &m.spec)),
        "call_count" => count.map_or(false_w, |c| crate::beam_ops::alloc_u64_gc(env, c.count())),
        "call_time" => time.map_or(false_w, |p| profile_term(env, p, false)),
        "call_memory" => memory.map_or(false_w, |p| profile_term(env, p, true)),
        _ => {
            // `all`: every item, or `false` for a function with none.
            if call.is_none()
                && meta.is_none()
                && count.is_none()
                && time.is_none()
                && memory.is_none()
            {
                return false_w;
            }
            let base = env.saved_words.len();
            let match_spec = call.map_or(false_w, |(spec, _)| match_spec_term(env, spec));
            env.saved_words.push(match_spec);
            let meta_ms = meta.map_or(false_w, |m| match_spec_term(env, &m.spec));
            env.saved_words.push(meta_ms);
            let call_memory = memory.map_or(false_w, |p| profile_term(env, p, true));
            env.saved_words.push(call_memory);
            let call_time = time.map_or(false_w, |p| profile_term(env, p, false));
            env.saved_words.push(call_time);
            let meta_term = match meta.and_then(|m| m.tracer()) {
                Some(tracer) => tracer_term(env, dir, tracer),
                None => false_w,
            };
            env.saved_words.push(meta_term);
            let call_count =
                count.map_or(false_w, |c| crate::beam_ops::alloc_u64_gc(env, c.count()));
            let [match_spec, meta_ms, call_memory, call_time, meta_term] = [
                env.saved_words[base],
                env.saved_words[base + 1],
                env.saved_words[base + 2],
                env.saved_words[base + 3],
                env.saved_words[base + 4],
            ];
            env.saved_words.truncate(base);
            alloc_keyed_list(
                env,
                atoms,
                &[
                    ("traced", traced(call)),
                    ("match_spec", match_spec),
                    ("meta", meta_term),
                    ("meta_match_spec", meta_ms),
                    ("call_memory", call_memory),
                    ("call_time", call_time),
                    ("call_count", call_count),
                ],
            )
        }
    }
}

/// `erts_internal:trace_info/3` for `session` (the legacy session for `None`):
/// `Item` of a process, a port, `new_ports` or a function.
fn eval_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    session: Option<i64>,
    subj: RawWord,
    item: RawWord,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(item_atom) = item.as_atom() else {
        // `trace_info` classifies the tracee before it reads the item: what is
        // not a tracee at all is `badopt`, naming argument 1.
        let tracee = subj.as_pid().is_some()
            || subj.as_port().is_some()
            || subj.tag() == dreamvm_core_word::TAG_TUPLE
            || subj.0 == dreamvm_core_word::EMPTY_TUPLE_RAW
            || subj.as_atom().is_some_and(|a| {
                matches!(
                    atoms.resolve(a).as_deref(),
                    Some(
                        "on_load"
                            | "send"
                            | "receive"
                            | "system"
                            | "trace"
                            | "new"
                            | "new_processes"
                            | "new_ports"
                    )
                ) || kctx.dir.whereis_name(a).is_some()
            });
        let cause = (!tracee).then_some("badopt");
        return Err(raise_bif_cause(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            cause,
        ));
    };
    let Some(item_name) = atoms.resolve(item_atom) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };

    let subj_name = subj.as_atom().and_then(|a| atoms.resolve(a));
    if subj_name.as_deref() == Some("trace") {
        let (max_queue, dropped) = match session {
            None => (None, 0),
            Some(id) => kctx
                .dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .session_budget(id)
                .unwrap_or((None, 0)),
        };
        return match item_name.as_str() {
            "dropped" => {
                let dropped_w =
                    crate::beam_ops::alloc_i64_gc(env, i64::try_from(dropped).unwrap_or(i64::MAX));
                Ok(alloc_tuple_gc(env, &[item, dropped_w]))
            }
            "max_queue" => {
                let max_q_w = match max_queue {
                    Some(n) => {
                        crate::beam_ops::alloc_i64_gc(env, i64::try_from(n).unwrap_or(i64::MAX))
                    }
                    None => RawWord::atom(atoms.intern("infinity")),
                };
                Ok(alloc_tuple_gc(env, &[item, max_q_w]))
            }
            "all" => {
                let max_q_w = match max_queue {
                    Some(n) => {
                        crate::beam_ops::alloc_i64_gc(env, i64::try_from(n).unwrap_or(i64::MAX))
                    }
                    None => RawWord::atom(atoms.intern("infinity")),
                };
                // A general integer may come back boxed: rooted across the dropped
                // readback allocation, which can collect.
                env.saved_words.push(max_q_w);
                let dropped_w =
                    crate::beam_ops::alloc_i64_gc(env, i64::try_from(dropped).unwrap_or(i64::MAX));
                let max_q_w = env.saved_words.pop().unwrap_or(max_q_w);
                let all_list = alloc_keyed_list(
                    env,
                    atoms,
                    &[("dropped", dropped_w), ("max_queue", max_q_w)],
                );
                Ok(alloc_tuple_gc(env, &[item, all_list]))
            }
            _ => Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            )),
        };
    }
    if subj_name.as_deref() == Some("on_load")
        && let Some(cs) = env.code_server
    {
        let request = cs.on_load_request(session);
        let Some(value) = on_load_trace_info(env, kctx.dir, atoms, &request, &item_name) else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        return Ok(alloc_tuple_gc(env, &[item, value]));
    }
    // The tracing new processes start with (`trace_info_pid`); a default
    // tracer that has exited traces nothing (`get_new_p_tracing`).
    if matches!(subj_name.as_deref(), Some("new" | "new_processes")) {
        let entry = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .new_procs
            .iter()
            .find(|t| t.session == session)
            .copied()
            .filter(|t| is_module_tracer(t.tracer) || kctx.dir.is_alive_or_open(t.tracer));
        return match item_name.as_str() {
            "flags" => {
                let list = trace_flag_list(env, atoms, entry.map_or(0, |t| t.flags));
                Ok(alloc_tuple_gc(env, &[item, list]))
            }
            "tracer" => {
                let tracer = entry.map_or(RawWord::nil(), |t| tracer_term(env, kctx.dir, t.tracer));
                Ok(alloc_tuple_gc(env, &[item, tracer]))
            }
            _ => Err(raise_bif_cause(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                None,
            )),
        };
    }

    // A port, or the tracing new ports start with (`trace_info_pid`).
    let port_entry = if subj.as_port().is_some() {
        let Some(tracers) = kctx.dir.subsystems().and_then(|s| s.port_tracing(subj)) else {
            return Ok(RawWord::atom(ATOM_UNDEFINED));
        };
        Some(tracers.into_iter().find(|t| t.session == session))
    } else if subj.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("new_ports") {
        Some(
            kctx.dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .new_ports_of(session),
        )
    } else {
        None
    };
    if let Some(entry) = port_entry {
        // A tracer that has exited traces nothing (`erts_is_tracer_ref_proc_enabled`).
        let entry =
            entry.filter(|t| is_module_tracer(t.tracer) || kctx.dir.is_alive_or_open(t.tracer));
        let value = match item_name.as_str() {
            "flags" => {
                // `build_trace_flags_term` conses the flags in its own order.
                let mut list = RawWord::nil();
                for name in flags::flag_atoms(entry.map_or(0, |t| t.flags)) {
                    list = alloc_cons_gc(env, RawWord::atom(atoms.intern(name)), list);
                }
                list
            }
            "tracer" => entry.map_or(RawWord::nil(), |t| tracer_term(env, kctx.dir, t.tracer)),
            _ => {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            }
        };
        return Ok(alloc_tuple_gc(env, &[item, value]));
    }

    if subj.as_pid().is_some() {
        // `trace_info_pid` answers only these two items for a process.
        if !matches!(item_name.as_str(), "flags" | "tracer") {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        if subj == env.self_pid {
            let value = own_trace_info(env, kctx.dir, atoms, session, &item_name);
            return Ok(alloc_tuple_gc(env, &[item, value]));
        }
        // Another process answers from its own state, in order after this
        // process's earlier signals to it (`ErtsTraceInfoProcReq`). The
        // outstanding readback's completion settles before the liveness
        // fallback, so a stored answer is not left in the shared slot when
        // the target has since exited.
        if let Some(reply) = env
            .cold_suspended
            .as_mut()
            .and_then(|c| c.process_info_reply.take())
        {
            let reply_w = reply.materialize_into(env.heap);
            let value = match crate::cluster::tuple2_elements(env.heap, reply_w) {
                Some([_, value]) => value,
                // It exited first.
                None if reply_w == RawWord::atom(ATOM_UNDEFINED) => return Ok(reply_w),
                // A native process keeps no trace flags.
                None => RawWord::nil(),
            };
            return Ok(alloc_tuple_gc(env, &[item, value]));
        }
        if !kctx.dir.is_alive(subj) {
            return Ok(RawWord::atom(ATOM_UNDEFINED));
        }
        let session_w = session.map_or(RawWord::atom(ATOM_UNDEFINED), RawWord::small);
        let ask = alloc_tuple_gc(env, &[item, session_w]);
        let items = DetachedTerm::from_owner(env.heap, ask);
        return Err(crate::cluster::park_on_target_answer(
            env,
            kctx,
            pc,
            reds,
            subj,
            items,
            crate::cluster::TRACE_INFO_ASK,
        ));
    }

    if let Some(cs) = env.code_server
        && let Some((m, f, a)) = env
            .heap
            .with_turn_read(subj, |read, bw| {
                if read.tuple_arity(bw)? != 3 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.as_atom()?,
                    read.tuple_element_1based(bw, 2)?.as_atom()?,
                    otp_small(read.tuple_element_1based(bw, 3)?.raw())?,
                ))
            })
            .flatten()
    {
        // `trace_info_func` (erl_bif_trace.c) rejects any other item before it
        // looks the function up.
        if !matches!(
            item_name.as_str(),
            "traced"
                | "match_spec"
                | "meta"
                | "meta_match_spec"
                | "call_count"
                | "call_time"
                | "call_memory"
                | "all"
        ) {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        let Some(bp) = u8::try_from(a)
            .ok()
            .and_then(|a| cs.session_breakpoint(session, m, f, a))
        else {
            return Ok(alloc_tuple_gc(env, &[item, RawWord::atom(ATOM_UNDEFINED)]));
        };
        let value = function_trace_info(env, kctx.dir, atoms, bp.as_deref(), &item_name);
        return Ok(alloc_tuple_gc(env, &[item, value]));
    }

    // Neither a pid, a port, nor an MFA: `badopt` names the tracee argument.
    Err(raise_bif_cause(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        Some("badopt"),
    ))
}
fn eval_seq_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let what_w = env.regs[0];
    let mut val_w = env.regs[1];
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(what_str) = what_w.as_atom().and_then(|id| atoms.resolve(id)) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let cur_ep = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);

    if what_str.as_str() == "sequential_trace_token" {
        let prev_tok = env.cold_suspended.as_ref().and_then(|c| c.seq_token);
        let prev_word = match prev_tok {
            None => RawWord::nil(),
            Some(t) => {
                // Building the previous-token tuple can collect: the tuple
                // builder roots the incoming value through its saved slot,
                // so the replacement below must read the relocated word,
                // not this local's pre-call copy.
                env.saved_words.push(val_w);
                let tup = alloc_tuple_gc(
                    env,
                    &[
                        RawWord::small(t.flags as i64),
                        t.label,
                        seq_counter_word(t.serial),
                        t.sender,
                        seq_counter_word(t.lastcnt),
                    ],
                );
                val_w = env.saved_words.pop().unwrap_or(val_w);
                tup
            }
        };
        if val_w.is_nil() {
            let keep_causal = if let Some(cold) = env.cold_suspended.as_mut() {
                cold.seq_token = None;
                cold.causal_token.is_some()
            } else {
                false
            };
            if !keep_causal {
                *kctx.gates &= !gate_bits::SEQ_CAUSAL;
            }
            return Ok(prev_word);
        }
        let parsed = env
            .heap
            .with_turn_read(val_w, |read, bw| {
                if read.tuple_arity(bw)? != 5 {
                    return None;
                }
                let fl = read.tuple_element_1based(bw, 1)?.as_small()? as u8;
                let lbl = read.tuple_element_1based(bw, 2)?.raw();
                let ser = seq_counter_of(read.tuple_element_1based(bw, 3)?.raw())?;
                let snd = read.tuple_element_1based(bw, 4)?.raw();
                let lcnt = seq_counter_of(read.tuple_element_1based(bw, 5)?.raw())?;
                snd.as_pid()?;
                Some((fl, lbl, ser, snd, lcnt))
            })
            .flatten();
        let Some((fl, lbl, ser, snd, lcnt)) = parsed else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        let cold = ensure_cold_state(env.cold_suspended);
        cold.seq_reset_epoch = cur_ep;
        cold.seq_trace_clock = ser;
        cold.seq_trace_lastcnt = lcnt;
        kctx.dir.note_seq_token();
        cold.seq_token = Some(ActorSeqToken {
            flags: fl,
            label: lbl,
            serial: ser,
            sender: snd,
            lastcnt: lcnt,
        });
        *kctx.gates |= gate_bits::SEQ_CAUSAL;
        return Ok(prev_word);
    }

    fn ensure_tok<'a>(
        cold_opt: &'a mut Option<
            Box<
                dreamvm_core_actor::ColdSuspendedState,
                dreamvm_core_heap::OriginAlloc<dreamvm_core_heap::Processes>,
            >,
        >,
        gates: &mut u32,
        self_pid: RawWord,
        cur_ep: u64,
    ) -> &'a mut dreamvm_core_actor::ColdSuspendedState {
        let cold = ensure_cold_state(cold_opt);
        cold.seq_reset_epoch = cur_ep;
        if cold.seq_token.is_none() {
            cold.seq_token = Some(ActorSeqToken {
                flags: 0,
                label: RawWord::small(0),
                serial: 0,
                sender: self_pid,
                lastcnt: cold.seq_trace_lastcnt,
            });
        }
        *gates |= gate_bits::SEQ_CAUSAL;
        cold
    }

    match what_str.as_str() {
        "label" => {
            kctx.dir.note_seq_token();
            let cold = ensure_tok(env.cold_suspended, kctx.gates, env.self_pid, cur_ep);
            let tok = cold.seq_token.as_mut().unwrap();
            let prev = tok.label;
            tok.label = val_w;
            Ok(prev)
        }
        "serial" => {
            let parsed = env
                .heap
                .with_turn_read(val_w, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    let lc = seq_counter_of(read.tuple_element_1based(bw, 1)?.raw())?;
                    let sr = seq_counter_of(read.tuple_element_1based(bw, 2)?.raw())?;
                    Some((lc, sr))
                })
                .flatten();
            let Some((new_lc, new_sr)) = parsed else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let (prev_lc, prev_sr) = {
                kctx.dir.note_seq_token();
                let cold = ensure_tok(env.cold_suspended, kctx.gates, env.self_pid, cur_ep);
                let tok = cold.seq_token.as_mut().unwrap();
                let p = (tok.lastcnt, tok.serial);
                tok.lastcnt = new_lc;
                tok.serial = new_sr;
                cold.seq_trace_lastcnt = new_lc;
                cold.seq_trace_clock = new_sr;
                p
            };
            Ok(alloc_tuple_gc(
                env,
                &[seq_counter_word(prev_lc), seq_counter_word(prev_sr)],
            ))
        }
        "send"
        | "receive"
        | "print"
        | "timestamp"
        | "strict_monotonic_timestamp"
        | "monotonic_timestamp" => {
            let bit = match what_str.as_str() {
                "send" => SEQ_SEND,
                "receive" => SEQ_RECEIVE,
                "print" => SEQ_PRINT,
                "timestamp" => SEQ_TIMESTAMP,
                "strict_monotonic_timestamp" => SEQ_STRICT_MON_TS,
                _ => SEQ_MON_TS,
            };
            let new_bool = if val_w == RawWord::atom(ATOM_TRUE) {
                true
            } else if val_w == RawWord::atom(ATOM_FALSE) {
                false
            } else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            kctx.dir.note_seq_token();
            let cold = ensure_tok(env.cold_suspended, kctx.gates, env.self_pid, cur_ep);
            let tok = cold.seq_token.as_mut().unwrap();
            let prev = (tok.flags & bit) != 0;
            // Every flag, the three timestamp kinds included, is an independent bit
            // (`erts_seq_trace`); the event builder picks which timestamp to emit.
            if new_bool {
                tok.flags |= bit;
            } else {
                tok.flags &= !bit;
            }
            Ok(bool_word(prev))
        }
        _ => Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        )),
    }
}

fn eval_seq_trace_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let what_w = env.regs[0];
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(what_str) = what_w.as_atom().and_then(|id| atoms.resolve(id)) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let _ = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    let tok_opt = env.cold_suspended.as_ref().and_then(|c| c.seq_token);

    match what_str.as_str() {
        "label" => match tok_opt {
            None => Ok(RawWord::nil()),
            Some(tok) => Ok(alloc_tuple_gc(env, &[what_w, tok.label])),
        },
        "serial" => match tok_opt {
            None => Ok(RawWord::nil()),
            Some(tok) => {
                let pair = alloc_tuple_gc(
                    env,
                    &[seq_counter_word(tok.lastcnt), seq_counter_word(tok.serial)],
                );
                Ok(alloc_tuple_gc(env, &[what_w, pair]))
            }
        },
        "send"
        | "receive"
        | "print"
        | "timestamp"
        | "strict_monotonic_timestamp"
        | "monotonic_timestamp" => {
            let bit = match what_str.as_str() {
                "send" => SEQ_SEND,
                "receive" => SEQ_RECEIVE,
                "print" => SEQ_PRINT,
                "timestamp" => SEQ_TIMESTAMP,
                "strict_monotonic_timestamp" => SEQ_STRICT_MON_TS,
                _ => SEQ_MON_TS,
            };
            let on = tok_opt.is_some_and(|t| (t.flags & bit) != 0);
            Ok(alloc_tuple_gc(env, &[what_w, bool_word(on)]))
        }
        _ => Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        )),
    }
}

fn eval_seq_trace_print(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    has_label_arg: bool,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let _ = sync_actor_seq_epoch(env.cold_suspended, kctx.gates, kctx.dir);
    let Some(tok_snapshot) = env.cold_suspended.as_ref().and_then(|c| c.seq_token) else {
        return Ok(RawWord::atom(ATOM_FALSE));
    };
    // `seq_trace_print_1,2` answer `true` and advance the serial whenever a token is
    // present (and its label matches); the `print` flag only gates the output.
    let msg_w = if has_label_arg {
        let label_arg = env.regs[0];
        if !eq_exact(env.heap, env.atoms, label_arg, tok_snapshot.label) {
            return Ok(RawWord::atom(ATOM_FALSE));
        }
        env.regs[1]
    } else {
        env.regs[0]
    };

    let (lastcnt, serial, label_w) = {
        let cold = env.cold_suspended.as_mut().unwrap();
        cold.seq_trace_clock = cold.seq_trace_clock.wrapping_add(1);
        let tok = cold.seq_token.as_mut().unwrap();
        tok.serial = cold.seq_trace_clock;
        tok.lastcnt = cold.seq_trace_lastcnt;
        tok.sender = env.self_pid;
        (tok.lastcnt, tok.serial, tok.label)
    };

    if (tok_snapshot.flags & SEQ_PRINT) != 0
        && let Some(atoms) = env.atoms
        && let Some(seq_tracer) = kctx
            .dir
            .get_system_seq_tracer()
            .filter(|&tr| tr != env.self_pid && !seq_trace_hidden(env))
    {
        let ev_det = build_seq_trace_event_detached(
            env.heap,
            atoms,
            tok_snapshot.flags,
            label_w,
            "print",
            lastcnt,
            serial,
            env.self_pid,
            RawWord::nil(),
            msg_w,
        );
        flush_gc_traces(env, kctx.events);
        kctx.events.push(KernelTurnEvent::TraceDeliver {
            tracer: seq_tracer,
            payload: ev_det,
            has_scheduler_id: None,
        });
    }
    Ok(RawWord::atom(ATOM_TRUE))
}

/// `erts_debug:breakpoint/2` (`erts_debug_breakpoint_2` in `beam_debug.c`): sets
/// or clears the debug mark, which reroutes a call to the process's
/// `error_handler:breakpoint/3`, on every loaded function matching
/// `{M, F, A}` (trailing fields may be `'_'`) except BIFs, and answers how many
/// matched. `int:i/1` interprets a module this way.
pub(crate) fn eval_debug_breakpoint(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    let cs = env.code_server?;
    let on = if env.regs[1] == RawWord::atom(ATOM_TRUE) {
        Some(true)
    } else if env.regs[1] == RawWord::atom(ATOM_FALSE) {
        Some(false)
    } else {
        None
    };
    let wild = |w: RawWord| {
        w.as_atom()
            .is_some_and(|a| atoms.resolve(a).as_deref() == Some("_"))
    };
    let pattern = env
        .heap
        .with_turn_read(env.regs[0], |read, bw| {
            if read.tuple_arity(bw)? != 3 {
                return None;
            }
            let m_w = read.tuple_element_1based(bw, 1)?.raw();
            let f_w = read.tuple_element_1based(bw, 2)?.raw();
            let a_w = read.tuple_element_1based(bw, 3)?.raw();
            let (m_atom, f_atom) = (m_w.as_atom()?, f_w.as_atom()?);
            let arity = match otp_small(a_w) {
                Some(n) => Some(n),
                None if wild(a_w) => None,
                None => return None,
            };
            // Once a field is `'_'`, every later one must be.
            match (wild(m_w), wild(f_w), arity) {
                (false, false, arity) => Some((Some(m_atom), Some(f_atom), arity)),
                (false, true, None) => Some((Some(m_atom), None, None)),
                (true, true, None) => Some((None, None, None)),
                _ => None,
            }
        })
        .flatten();
    let (Some(on), Some((mod_pat, fun_pat, arity_pat))) = (on, pattern) else {
        return Some(Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        )));
    };
    // An arity no function can have matches nothing.
    let matched = match arity_pat.map(u8::try_from) {
        Some(Err(_)) => 0,
        arity => cs.set_debug_breakpoints(
            mod_pat,
            fun_pat,
            arity.and_then(Result::ok),
            on,
            |(m, f, a)| {
                atoms
                    .with_pair_str(m, f, |m, f| {
                        dreamvm_core_bif::canonical_bifs::is_canonical_bif(m, f, u32::from(a))
                    })
                    .unwrap_or(false)
            },
        ),
    };
    Some(Ok(RawWord::small(matched as i64)))
}

/// `erts_debug:get_internal_state/1` and `set_internal_state/2`, OTP's emulator
/// test interface (`erl_bif_info.c`). Both raise `undef` until
/// `set_internal_state(available_internal_state, true)` enables it; the keys
/// DREAM has no counterpart for raise `badarg`.
pub(crate) fn try_eval_internal_state_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let setting = match (fname, arity) {
        ("get_internal_state", 1) => false,
        ("set_internal_state", 2) => true,
        _ => return None,
    };
    let atoms = env.atoms?;
    let cs = env.code_server?;
    let key = env.regs[0].as_atom().and_then(|a| atoms.resolve(a));
    let value = env.regs[1];
    let raise = |env: &mut InterpTurnEnv<'_, '_>, reason: u32| {
        Some(Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(reason),
        )))
    };
    if setting
        && key.as_deref() == Some("available_internal_state")
        && (value == RawWord::atom(ATOM_TRUE) || value == RawWord::atom(ATOM_FALSE))
    {
        let on = value == RawWord::atom(ATOM_TRUE);
        let prev = cs
            .available_internal_state
            .swap(on, core::sync::atomic::Ordering::AcqRel);
        if on {
            let pid =
                dreamvm_core_heap::term_printer::local_pid_text(env.self_pid).unwrap_or_default();
            let node = kctx
                .dir
                .subsystems()
                .is_some_and(|s| s.dist_is_alive())
                .then(|| atoms.resolve(kctx.dir.local_node_atom()))
                .flatten()
                .map_or_else(String::new, |node| format!("on node {node} "));
            crate::beam_ops::report_emulator_log(
                env,
                kctx,
                crate::beam_ops::EmulatorLogLevel::Warning,
                &format!(
                    "Process {pid} {node}enabled access to the emulator internal state.\n\
                     NOTE: This is an erts internal test feature and should *only* be used \
                     by OTP test-suites.\n"
                ),
            );
        }
        return Some(Ok(bool_word(prev)));
    }
    if !cs
        .available_internal_state
        .load(core::sync::atomic::Ordering::Acquire)
    {
        return raise(env, ATOM_UNDEF);
    }
    let answer = match (setting, key.as_deref()) {
        (false, Some("available_internal_state")) => RawWord::atom(ATOM_TRUE),
        (false, Some("reds_left")) => RawWord::small(i64::from(reds)),
        // A build without `FORCE_HEAP_FRAGS` or `ETS_DBG_FORCE_TRAP`.
        (false, Some("force_heap_frags")) => RawWord::atom(ATOM_FALSE),
        (false, Some("debugger_support")) => bool_word(cs.debugger.enabled()),
        // A value other than `true` is answered, not raised (`erl_bif_info.c`).
        (true, Some("debugger_support")) if value == RawWord::atom(ATOM_TRUE) => {
            cs.debugger.enable();
            RawWord::atom(ATOM_OK)
        }
        (true, Some("debugger_support")) => RawWord::atom(ATOM_BADARG),
        (true, Some("ets_force_trap")) => RawWord::atom(atoms.intern("notsup")),
        // Every collection a `long_gc` monitor times sleeps this long first.
        (true, Some("test_long_gc_sleep")) if value.as_small().is_some_and(|ms| ms >= 0) => {
            let ms = value.as_small().map_or(0, i64::unsigned_abs);
            kctx.dir.monitor_flags.set_test_long_gc_sleep(ms);
            RawWord::atom(ATOM_TRUE)
        }
        // Puts the scheduler thread to sleep, as the test feature means to: the
        // turn runs that much longer without scheduling out.
        (true, Some("sleep")) if value.as_small().is_some() => {
            let ms = value.as_small().map_or(0, |ms| ms.max(0).unsigned_abs());
            std::thread::sleep(std::time::Duration::from_millis(ms));
            RawWord::atom(ATOM_TRUE)
        }
        _ => return raise(env, ATOM_BADARG),
    };
    Some(Ok(answer))
}

/// The `erlang:system_info(multi_scheduling)` atom for `state`.
pub(crate) fn multi_scheduling_atom(
    atoms: &AtomTable,
    state: dreamvm_core_actor::MultiScheduling,
) -> RawWord {
    RawWord::atom(atoms.intern(match state {
        dreamvm_core_actor::MultiScheduling::Enabled => "enabled",
        dreamvm_core_actor::MultiScheduling::Blocked => "blocked",
        dreamvm_core_actor::MultiScheduling::BlockedNormal => "blocked_normal",
    }))
}

/// The `scheduler_bind_type` atom for a stored order index.
pub(crate) fn scheduler_bind_type_atom(atoms: &AtomTable, order: u8) -> RawWord {
    let names = &dreamvm_core_code::cpu_topology::SCHEDULER_BIND_TYPES;
    RawWord::atom(atoms.intern(names.get(order as usize).copied().unwrap_or(names[0])))
}

/// Replaces the system `max_heap_size` default with the setting `next` derives
/// from the value being replaced, and returns that value. Deriving and
/// publishing are one atomic step, so the flags an integer size inherits are
/// those of the value returned. `None` when `next` rejects the request.
fn replace_system_max_heap(
    cs: &dreamvm_core_code::CodeServer,
    next: impl Fn(dreamvm_core_heap::MaxHeapSize) -> Option<dreamvm_core_heap::MaxHeapSize>,
) -> Option<dreamvm_core_heap::MaxHeapSize> {
    use core::sync::atomic::Ordering::{AcqRel, Acquire};
    cs.max_heap_size
        .try_update(AcqRel, Acquire, |packed| {
            next(dreamvm_core_heap::MaxHeapSize::unpack(packed)).map(|m| m.pack())
        })
        .ok()
        .map(dreamvm_core_heap::MaxHeapSize::unpack)
}

fn eval_system_flag(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let flag_w = env.regs[0];
    let val_w = env.regs[1];
    let Some(atoms) = env.atoms else {
        return Some(Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        )));
    };
    // `system_flag_2` (`bif.c`) answers a flag it does not know, a non-atom
    // included, with `badarg` and `cause => badopt`.
    let badopt = |env: &mut InterpTurnEnv<'_, '_>| {
        let args = [flag_w, val_w];
        Some(Err(crate::beam_ops::raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            atoms.intern("erlang"),
            atoms.intern("system_flag"),
            &args,
            Some("erl_erts_errors"),
            Some("badopt"),
        )))
    };
    let Some(flag_str) = flag_w.as_atom().and_then(|id| atoms.resolve(id)) else {
        return badopt(env);
    };
    match flag_str.as_str() {
        "scheduler_wall_time" => {
            let enabled = if val_w == RawWord::atom(ATOM_TRUE) {
                true
            } else if val_w == RawWord::atom(ATOM_FALSE) {
                false
            } else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let previous = kctx.dir.set_scheduler_wall_time(env.self_pid, enabled);
            Some(Ok(RawWord::atom(if previous {
                ATOM_TRUE
            } else {
                ATOM_FALSE
            })))
        }
        // DREAM runs in `no_time_warp` mode, whose time offset is final from
        // boot, so finalizing reports `final` as ERTS does in that mode.
        // Only `{time_offset, finalize}` is a flag; any other value is unknown.
        "time_offset" => {
            if val_w.as_atom().and_then(|id| atoms.resolve(id)).as_deref() != Some("finalize") {
                return badopt(env);
            }
            Some(Ok(RawWord::atom(atoms.intern("final"))))
        }
        "reset_seq_trace" => {
            if val_w != RawWord::atom(ATOM_TRUE) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let new_ep = kctx.dir.reset_seq_trace();
            let keep_causal = if let Some(cold) = env.cold_suspended.as_mut() {
                cold.seq_reset_epoch = new_ep;
                cold.seq_trace_clock = 0;
                cold.seq_trace_lastcnt = 0;
                cold.seq_token = None;
                cold.causal_token.is_some()
            } else {
                false
            };
            if !keep_causal {
                *kctx.gates &= !gate_bits::SEQ_CAUSAL;
            }
            Some(Ok(RawWord::atom(ATOM_TRUE)))
        }
        "sequential_tracer" => {
            let next = if val_w == RawWord::atom(ATOM_FALSE) {
                None
            } else if kctx.dir.is_alive_or_open(val_w) {
                // `erts_set_system_seq_tracer`: only a live local process or open
                // port is admitted as the tracer.
                Some(val_w)
            } else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev = kctx.dir.set_system_seq_tracer(next);
            Some(Ok(prev.unwrap_or(RawWord::atom(ATOM_FALSE))))
        }
        "backtrace_depth" => {
            // A nonnegative small, kept at most 64 (`MAX_BACKTRACE_SIZE`, bif.c).
            let Some(d) = val_w
                .as_small()
                .filter(|&n| n >= 0)
                .map(|n| n.min(64) as u32)
            else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev = env.code_server.map_or(8, |cs| {
                cs.backtrace_depth
                    .swap(d, core::sync::atomic::Ordering::AcqRel)
            });
            Some(Ok(RawWord::small(i64::from(prev))))
        }
        "schedulers_online" => {
            let total = kctx.dir.num_schedulers();
            let Some(n) = val_w
                .as_small()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| (1..=total).contains(&v))
            else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev = kctx.dir.set_online_schedulers(n);
            Some(Ok(RawWord::small(prev as i64)))
        }
        "min_heap_size" => {
            let Some(n) = val_w.as_small().and_then(|v| usize::try_from(v).ok()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let rounded = dreamvm_core_code::otp_next_heap_size(n.max(1));
            let prev = env.code_server.map_or(233, |cs| {
                cs.min_heap_size
                    .swap(rounded, core::sync::atomic::Ordering::AcqRel)
            });
            Some(Ok(RawWord::small(prev as i64)))
        }
        "min_bin_vheap_size" => {
            let Some(n) = val_w.as_small().and_then(|v| usize::try_from(v).ok()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            // `system_flag_2` replaces BIN_VH_MIN_SIZE with the table size for `n`.
            let rounded = dreamvm_core_code::otp_next_heap_size(n);
            let prev = env.code_server.map_or(46_422, |cs| {
                cs.min_bin_vheap_size
                    .swap(rounded, core::sync::atomic::Ordering::AcqRel)
            });
            Some(Ok(RawWord::small(prev as i64)))
        }
        "fullsweep_after" => {
            let Some(n) = val_w
                .as_small()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&v| v <= usize::from(u16::MAX))
            else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev = env.code_server.map_or(65_535, |cs| {
                cs.fullsweep_after
                    .swap(n, core::sync::atomic::Ordering::AcqRel)
            });
            Some(Ok(RawWord::small(prev as i64)))
        }
        "system_logger" => {
            let logger_atom = RawWord::atom(atoms.intern("logger"));
            let valid = val_w.as_pid().is_some()
                || val_w == logger_atom
                || val_w == RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED);
            if !valid {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            let previous = env.code_server.map_or(0, |cs| {
                cs.system_logger
                    .swap(val_w.0, core::sync::atomic::Ordering::AcqRel)
            });
            Some(Ok(match previous {
                0 => logger_atom,
                raw => RawWord(raw),
            }))
        }
        "cpu_topology" => {
            crate::beam_ops::report_emulator_log(
                env,
                kctx,
                crate::beam_ops::EmulatorLogLevel::Warning,
                "A call to erlang:system_flag(cpu_topology, _) was made.\n\
                 The cpu_topology argument is deprecated and scheduled\n\
                 for removal in Erlang/OTP 18. For more information\n\
                 see the erlang:system_flag/2 documentation.\n",
            );
            let parsed = env
                .heap
                .with_turn_read(val_w, |read, bw| {
                    dreamvm_core_code::cpu_topology::validate_cpu_topology_turn(read, bw, atoms)
                })
                .ok_or(dreamvm_core_code::cpu_topology::InvalidCpuTopology)
                .and_then(|r| r);
            let Ok(next_opt) = parsed else {
                // `system_flag(cpu_topology, T)` is `set_cpu_topology(T)`, which
                // raises with its own frame (`badarg_with_info`, erlang.erl).
                return Some(Err(crate::beam_ops::raise_bif_error_with_info(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    atoms.intern("erlang"),
                    atoms.intern("set_cpu_topology"),
                    &[val_w],
                    Some("erl_erts_errors"),
                    None,
                )));
            };
            let prev_defined = env.code_server.and_then(|cs| {
                let mut guard = cs
                    .defined_cpu_topology
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                core::mem::replace(&mut *guard, next_opt)
            });
            let prev_used = prev_defined
                .or_else(|| dreamvm_core_code::cpu_topology::detected_cpu_topology().cloned());
            let prev_word = match prev_used {
                Some(topo) => crate::beam_ops::materialize_cpu_shape(env, &topo.to_term_shape()),
                None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
            };
            Some(Ok(prev_word))
        }
        // `bif.c` answers `true` for `debug_flags` whatever the value (a debug-build hook).
        "debug_flags" => Some(Ok(RawWord::atom(ATOM_TRUE))),
        // DREAM keeps no scheduler statistics counters, so the three requests the
        // flag accepts change nothing; any other value is `badarg`.
        "scheduling_statistics" => {
            let accepted = val_w
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .is_some_and(|name| matches!(name.as_str(), "disable" | "enable" | "clear"));
            if accepted {
                Some(Ok(RawWord::atom(ATOM_TRUE)))
            } else {
                Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )))
            }
        }
        // The flat `{cpu, ...}` form `erlang:set_cpu_topology/1` hands the emulator;
        // the answer is the previous used topology in the same form.
        "internal_cpu_topology" => {
            let parsed = env
                .heap
                .with_turn_read(val_w, |read, bw| {
                    dreamvm_core_code::cpu_topology::validate_internal_cpu_topology_turn(
                        read, bw, atoms,
                    )
                })
                .ok_or(dreamvm_core_code::cpu_topology::InvalidCpuTopology)
                .and_then(|r| r);
            let Ok(next_opt) = parsed else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev_defined = env.code_server.and_then(|cs| {
                let mut guard = cs
                    .defined_cpu_topology
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                core::mem::replace(&mut *guard, next_opt)
            });
            let prev_used = prev_defined
                .or_else(|| dreamvm_core_code::cpu_topology::detected_cpu_topology().cloned());
            let prev_word = match prev_used {
                Some(topo) => crate::beam_ops::materialize_internal_cpu_topology(env, &topo),
                None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
            };
            Some(Ok(prev_word))
        }
        "multi_scheduling" => {
            let request = val_w.as_atom().and_then(|a| atoms.resolve(a));
            let state = match request.as_deref() {
                Some("block") => kctx.dir.block_multi_scheduling(env.self_pid, false),
                Some("block_normal") => kctx.dir.block_multi_scheduling(env.self_pid, true),
                Some("unblock") => kctx.dir.unblock_multi_scheduling(env.self_pid, false),
                Some("unblock_normal") => kctx.dir.unblock_multi_scheduling(env.self_pid, true),
                _ => {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                }
            };
            Some(Ok(multi_scheduling_atom(atoms, state)))
        }
        "dirty_cpu_schedulers_online" => {
            let Some(prev) = val_w
                .as_small()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| kctx.dir.set_dirty_cpu_schedulers_online(n))
            else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            Some(Ok(RawWord::small(prev as i64)))
        }
        "outstanding_system_requests_limit" => {
            // `erts_set_outstanding_system_requests_limit` (`beam_bif_load.c`)
            // accepts 1 up to `ERTS_MAX_PROCESSES`.
            const MAX_PROCESSES: i64 = (1 << 27) - 1;
            let (Some(limit), Some(cs)) = (
                val_w.as_small().filter(|n| (1..=MAX_PROCESSES).contains(n)),
                env.code_server,
            ) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev = cs
                .outstanding_system_requests_limit
                .swap(limit as usize, core::sync::atomic::Ordering::AcqRel);
            let prev = if prev == 0 {
                2 * kctx.dir.num_schedulers()
            } else {
                prev
            };
            Some(Ok(RawWord::small(prev as i64)))
        }
        "scheduler_bind_type" => {
            crate::beam_ops::report_emulator_log(
                env,
                kctx,
                crate::beam_ops::EmulatorLogLevel::Warning,
                "A call to erlang:system_flag(scheduler_bind_type, _) was\n\
                 made. The scheduler_bind_type argument is deprecated and\n\
                 scheduled for removal in Erlang/OTP 18. For more\n\
                 information see the erlang:system_flag/2 documentation.\n",
            );
            // `erts_bind_schedulers` (`erl_cpu_topology.c`) needs a known order
            // and a CPU topology. Schedulers record the order without binding.
            let order = val_w
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .and_then(|name| dreamvm_core_code::cpu_topology::scheduler_bind_type_index(&name))
                .filter(|_| dreamvm_core_code::cpu_topology::detected_cpu_topology().is_some());
            let (Some(order), Some(cs)) = (order, env.code_server) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let prev = cs
                .scheduler_bind_type
                .swap(order, core::sync::atomic::Ordering::AcqRel);
            Some(Ok(scheduler_bind_type_atom(atoms, prev)))
        }
        "erts_alloc" => {
            // `erts_alloc_set_dyn_param` (`erl_alloc.c`): `{Allocator, Param, Int}`
            // naming one of OTP's allocators. DREAM runs none of them, which OTP
            // answers with `notsup`.
            const ALLOCATORS: [&str; 12] = [
                "sys_alloc",
                "temp_alloc",
                "sl_alloc",
                "std_alloc",
                "ll_alloc",
                "eheap_alloc",
                "ets_alloc",
                "fix_alloc",
                "literal_alloc",
                "binary_alloc",
                "driver_alloc",
                "test_alloc",
            ];
            let known = env
                .heap
                .with_turn_read(val_w, |read, bw| {
                    if read.tuple_arity(bw)? != 3 {
                        return None;
                    }
                    let alloc = read.tuple_element_1based(bw, 1)?.as_atom()?;
                    read.tuple_element_1based(bw, 2)?.as_atom()?;
                    let value = read.tuple_element_1based(bw, 3)?.raw();
                    let is_big = value.tag() == dreamvm_core_word::TAG_BOXED
                        && read
                            .space_slice(value.0)
                            .get(value.ptr_index())
                            .is_some_and(|h| {
                                (h.0 & dreamvm_core_word::HDR_SUBTAG_MASK)
                                    == dreamvm_core_word::HDR_BIG_INT
                            });
                    (value.as_small().is_some() || is_big).then_some(alloc)
                })
                .flatten()
                .and_then(|a| atoms.resolve(a))
                .is_some_and(|name| ALLOCATORS.contains(&name.as_str()));
            if !known {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            Some(Ok(RawWord::atom(atoms.intern("notsup"))))
        }
        "max_heap_size" => {
            // `system_flag_2` (`bif.c`): the flags of an integer size come from the
            // default being replaced, and a nonzero size below `H_MIN_SIZE` is a
            // `badarg`.
            let Some(cs) = env.code_server else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let min_heap = crate::beam_ops::system_min_heap_size(env) as u64;
            let Some(prev) = replace_system_max_heap(cs, |current| {
                crate::cluster::parse_max_heap_opt(env, val_w, current)
                    .filter(|m| m.size == 0 || m.size >= min_heap)
            }) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            Some(Ok(crate::beam_ops::alloc_max_heap_size_map(
                env, atoms, prev,
            )))
        }
        // `true` and `false` return the previous state and `reset` the
        // current one (`erl_msacc.c`); any other value is `badarg`.
        "microstate_accounting" => {
            let previous = if val_w == RawWord::atom(ATOM_TRUE) {
                kctx.dir.set_microstate_accounting(true)
            } else if val_w == RawWord::atom(ATOM_FALSE) {
                kctx.dir.set_microstate_accounting(false)
            } else if val_w == RawWord::atom(atoms.intern("reset")) {
                kctx.dir.reset_microstate_accounting()
            } else {
                let args = [flag_w, val_w];
                return Some(Err(crate::beam_ops::raise_bif_error_with_info(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    atoms.intern("erlang"),
                    atoms.intern("system_flag"),
                    &args,
                    Some("erl_erts_errors"),
                    None,
                )));
            };
            Some(Ok(RawWord::atom(if previous {
                ATOM_TRUE
            } else {
                ATOM_FALSE
            })))
        }
        // A 32-bit word; the previous one is returned (`erts_set_trace_control_word`).
        "trace_control_word" => {
            let Some(word) = val_w.as_small().and_then(|n| u32::try_from(n).ok()) else {
                let args = [flag_w, val_w];
                return Some(Err(crate::beam_ops::raise_bif_error_with_info(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_BADARG),
                    atoms.intern("erlang"),
                    atoms.intern("system_flag"),
                    &args,
                    Some("erl_erts_errors"),
                    None,
                )));
            };
            let previous = kctx
                .dir
                .trace_control_word
                .swap(word, core::sync::atomic::Ordering::Relaxed);
            Some(Ok(RawWord::small(i64::from(previous))))
        }
        _ => badopt(env),
    }
}

/// Canonical OTP 29 `F_TRACE_*` flag-bit layout, `erlang:trace/3` flag-atom parser,
/// and `erlang:trace_info/2` read-back ordering (`erts/emulator/beam/erl_bif_trace.c`).
pub mod flags {
    /// Call tracing: emit `{trace, Pid, call, {M,F,A}}` when MFA is entered.
    /// OTP: `F_TRACE_CALLS = F_TRACE_FLAG(7)` = `1 << 10`.
    pub const TRACE_CALLS: u32 = 1 << 10;

    /// Return-to tracing: emit when a traced call returns to the caller.
    /// OTP: `F_TRACE_RETURN_TO = F_TRACE_FLAG(13)` = `1 << 16`.
    pub const TRACE_RETURN_TO: u32 = 1 << 16;

    /// Send tracing: emit `{trace, Pid, send, Msg, To}` on every send.
    /// OTP: `F_TRACE_SEND = F_TRACE_FLAG(1)` = `1 << 4`.
    pub const TRACE_SEND: u32 = 1 << 4;

    /// Receive tracing: emit `{trace, Pid, 'receive', Msg}` on receive.
    /// OTP: `F_TRACE_RECEIVE = F_TRACE_FLAG(2)` = `1 << 5`.
    pub const TRACE_RECEIVE: u32 = 1 << 5;

    /// Process events: spawn, exit, link, unlink, getting_linked, etc.
    /// OTP: `F_TRACE_PROCS = F_TRACE_FLAG(8)` = `1 << 11`.
    pub const TRACE_PROCS: u32 = 1 << 11;

    /// GC tracing: emit `{trace, Pid, gc_minor_start/gc_minor_end, Info}`.
    /// OTP: `F_TRACE_GC = F_TRACE_FLAG(11)` = `1 << 14`.
    pub const TRACE_GC: u32 = 1 << 14;

    /// Scheduler tracing: emit `{trace, Pid, in/out, {M,F,A}}`.
    /// OTP: `F_TRACE_SCHED = F_TRACE_FLAG(10)` = `1 << 13`.
    pub const TRACE_SCHED: u32 = 1 << 13;

    /// Arity-only flag: `call` events carry only `{M, F, A}` not full args.
    /// OTP: `F_TRACE_ARITY_ONLY = F_TRACE_FLAG(12)` = `1 << 15`.
    pub const TRACE_ARITY_ONLY: u32 = 1 << 15;

    /// Set-on-spawn: newly spawned children inherit the trace flags.
    /// OTP: `F_TRACE_SOS = F_TRACE_FLAG(3)` = `1 << 6`.
    pub const TRACE_SOS: u32 = 1 << 6;

    /// Set-on-first-spawn: inherit trace on first spawn only.
    /// OTP: `F_TRACE_SOS1 = F_TRACE_FLAG(4)` = `1 << 7`.
    pub const TRACE_SOS1: u32 = 1 << 7;

    /// Set-on-link: inherit trace when linked.
    /// OTP: `F_TRACE_SOL = F_TRACE_FLAG(5)` = `1 << 8`.
    pub const TRACE_SOL: u32 = 1 << 8;

    /// Set-on-first-link: inherit on first link only.
    /// OTP: `F_TRACE_SOL1 = F_TRACE_FLAG(6)` = `1 << 9`.
    pub const TRACE_SOL1: u32 = 1 << 9;

    /// Scheduler-exit tracing (`exiting`).
    /// OTP: `F_TRACE_SCHED_EXIT = F_TRACE_FLAG(21)` = `1 << 24`.
    pub const TRACE_SCHED_EXIT: u32 = 1 << 24;

    /// Silent tracing: suppress call/return/exception trace delivery while set.
    /// OTP: `F_TRACE_SILENT = F_TRACE_FLAG(14)` = `1 << 17`.
    pub const TRACE_SILENT: u32 = 1 << 17;

    /// Port lifecycle events (`ports`).
    /// OTP: `F_TRACE_PORTS = F_TRACE_FLAG(19)` = `1 << 22`.
    pub const TRACE_PORTS: u32 = 1 << 22;

    /// Virtual-scheduling trace of processes (`running_procs`).
    /// OTP: `F_TRACE_SCHED_PROCS = F_TRACE_FLAG(18)` = `1 << 21`.
    pub const TRACE_SCHED_PROCS: u32 = 1 << 21;

    /// Virtual-scheduling trace of ports (`running_ports`).
    /// OTP: `F_TRACE_SCHED_PORTS = F_TRACE_FLAG(17)` = `1 << 20`.
    pub const TRACE_SCHED_PORTS: u32 = 1 << 20;

    /// Scheduler-id flag (`scheduler_id`).
    /// OTP: `F_TRACE_SCHED_NO = F_TRACE_FLAG(20)` = `1 << 23`.
    pub const TRACE_SCHED_NO: u32 = 1 << 23;

    /// `timestamp` flag (`ERTS_TRACE_FLG_NOW_TIMESTAMP`).
    pub const TRACE_TS_NOW: u32 = 1 << 0;

    /// `strict_monotonic_timestamp` flag (`ERTS_TRACE_FLG_STRICT_MONOTONIC_TIMESTAMP`).
    pub const TRACE_TS_STRICT_MONOTONIC: u32 = 1 << 1;

    /// `monotonic_timestamp` flag (`ERTS_TRACE_FLG_MONOTONIC_TIMESTAMP`).
    pub const TRACE_TS_MONOTONIC: u32 = 1 << 2;

    /// Mask covering the three timestamp-type bits (`ERTS_TRACE_TS_TYPE_MASK`).
    pub const TRACE_TS_TYPE_MASK: u32 =
        TRACE_TS_NOW | TRACE_TS_STRICT_MONOTONIC | TRACE_TS_MONOTONIC;

    /// Extract the active timestamp-type bit using OTP's least-significant-bit rule.
    #[inline]
    #[must_use]
    pub fn ts_type(flags: u32) -> u32 {
        (flags & TRACE_TS_TYPE_MASK).isolate_lowest_one()
    }

    /// Bitmask of all tracee-settable flags turned on by `erlang:trace(_, _, [all])`.
    pub const TRACEE_FLAGS: u32 = TRACE_PROCS
        | TRACE_CALLS
        | TRACE_SOS
        | TRACE_SOS1
        | TRACE_RECEIVE
        | TRACE_SOL
        | TRACE_SOL1
        | TRACE_SEND
        | TRACE_SCHED
        | TRACE_TS_TYPE_MASK
        | TRACE_GC
        | TRACE_ARITY_ONLY
        | TRACE_RETURN_TO
        | TRACE_SILENT
        | TRACE_SCHED_PROCS
        | TRACE_PORTS
        | TRACE_SCHED_PORTS
        | TRACE_SCHED_NO
        | TRACE_SCHED_EXIT;

    /// Parse an atom name to the corresponding OTP trace flag bitmask (`erts_trace_flag2bit`).
    #[must_use]
    pub fn flag_from_atom(name: &str) -> Option<u32> {
        match name {
            "call" => Some(TRACE_CALLS),
            "return_to" => Some(TRACE_RETURN_TO),
            "send" => Some(TRACE_SEND),
            "receive" => Some(TRACE_RECEIVE),
            "procs" => Some(TRACE_PROCS),
            "ports" => Some(TRACE_PORTS),
            "garbage_collection" => Some(TRACE_GC),
            "running" => Some(TRACE_SCHED),
            "running_procs" => Some(TRACE_SCHED_PROCS),
            "running_ports" => Some(TRACE_SCHED_PORTS),
            "scheduler_id" => Some(TRACE_SCHED_NO),
            "exiting" => Some(TRACE_SCHED_EXIT),
            "arity" => Some(TRACE_ARITY_ONLY),
            "silent" => Some(TRACE_SILENT),
            "set_on_spawn" => Some(TRACE_SOS),
            "set_on_first_spawn" => Some(TRACE_SOS1),
            "set_on_link" => Some(TRACE_SOL),
            "set_on_first_link" => Some(TRACE_SOL1),
            "timestamp" => Some(TRACE_TS_NOW),
            "monotonic_timestamp" => Some(TRACE_TS_MONOTONIC),
            "strict_monotonic_timestamp" => Some(TRACE_TS_STRICT_MONOTONIC),
            "all" => Some(TRACEE_FLAGS),
            _ => None,
        }
    }

    /// Build the flag atom name list in OTP's `ERTS_TFLAG__` sequence (`build_trace_flags_term`).
    #[must_use]
    pub fn flags_to_atoms(flags: u32) -> Vec<&'static str> {
        flag_atoms(flags).collect()
    }

    /// Iterate the canonical OTP flag names in `ERTS_TFLAG__` sequence.
    pub fn flag_atoms(flags: u32) -> impl DoubleEndedIterator<Item = &'static str> {
        [
            (TRACE_TS_NOW, "timestamp"),
            (TRACE_TS_STRICT_MONOTONIC, "strict_monotonic_timestamp"),
            (TRACE_TS_MONOTONIC, "monotonic_timestamp"),
            (TRACE_SEND, "send"),
            (TRACE_RECEIVE, "receive"),
            (TRACE_SOS, "set_on_spawn"),
            (TRACE_CALLS, "call"),
            (TRACE_PROCS, "procs"),
            (TRACE_SOS1, "set_on_first_spawn"),
            (TRACE_SOL, "set_on_link"),
            (TRACE_SOL1, "set_on_first_link"),
            (TRACE_SCHED, "running"),
            (TRACE_SCHED_EXIT, "exiting"),
            (TRACE_GC, "garbage_collection"),
            (TRACE_ARITY_ONLY, "arity"),
            (TRACE_RETURN_TO, "return_to"),
            (TRACE_SILENT, "silent"),
            (TRACE_SCHED_NO, "scheduler_id"),
            (TRACE_PORTS, "ports"),
            (TRACE_SCHED_PORTS, "running_ports"),
            (TRACE_SCHED_PROCS, "running_procs"),
        ]
        .into_iter()
        .filter_map(move |(bit, name)| (flags & bit != 0).then_some(name))
    }

    /// OTP's flags shared by process and port tracees (`ERTS_TRACEE_MODIFIER_FLAGS`).
    pub const TRACEE_MODIFIER_FLAGS: u32 =
        TRACE_SILENT | TRACE_TS_TYPE_MASK | TRACE_SCHED_NO | TRACE_RECEIVE | TRACE_SEND;
    /// OTP's complete port tracee mask (`PORT_TRACEE_FLAGS`).
    pub const PORT_TRACEE_FLAGS: u32 = TRACEE_MODIFIER_FLAGS | TRACE_PORTS | TRACE_SCHED_PORTS;
    /// OTP's complete process tracee mask (`PROCESS_TRACEE_FLAGS`).
    pub const PROCESS_TRACEE_FLAGS: u32 =
        (TRACEE_FLAGS & !PORT_TRACEE_FLAGS) | TRACEE_MODIFIER_FLAGS;
}

#[cfg(test)]
mod wide_counter_tests {
    use super::*;
    use dreamvm_core_actor::{LocalTimerWheel, MailboxQueue, XRegFile};
    use dreamvm_core_code::breakpoints::{BreakClasses, BreakOp, BreakpointChange, TraceMatch};
    use dreamvm_core_code::{CodeModule, CodeServer, FunctionDesc, NUM_F_REGS};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_word::SMALL_MAX;

    fn read_word_u64(heap: &RegionOwner, w: RawWord) -> u64 {
        if let Some(s) = w.as_small() {
            return u64::try_from(s).expect("non-negative small integer");
        }
        heap.with_turn_read(w, |read, bw| {
            let (is_neg, limbs) = dreamvm_core_heap::bigint::read_bigint_limbs(read, bw)?;
            assert!(!is_neg, "wide counter must be a positive bigint");
            assert_eq!(limbs.len(), 1, "u64 bigint fits in one limb");
            Some(limbs[0])
        })
        .flatten()
        .expect("expected positive integer word")
    }

    #[test]
    fn profile_term_and_alloc_u64_gc_box_wide_counters_without_truncation() {
        let mut heap = RegionOwner::with_capacity(64, 0);
        let mut cs = CodeServer::new();
        let mut funcs = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        funcs.push(FunctionDesc {
            fun_atom: 2,
            arity: 0,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        });
        let mut m = CodeModule::new(1, &[], [], &[], 0);
        m.functions = funcs.into_boxed_slice();
        let _ = cs.register_module(m);
        let mod_id = cs.active_id_of(1).expect("registered module id");
        let module = cs.get_by_id(mod_id).expect("registered module");
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut call_frames = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        let mut catch_frames = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        let mut saved_words = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut active_mod_id = mod_id;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];
        let self_pid = RawWord::local_pid(0, 0, 1);

        let mut env = InterpTurnEnv {
            self_pid,
            raising_bif: None,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reductions,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module,
            active_mod_id: &mut active_mod_id,
            code_server: Some(&cs),
            atoms: None,
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut young_stack_watermark,
            ic_table: &mut ic_table,
        };

        let above_small = (SMALL_MAX as u64) + 123;
        let above_i64_max = (i64::MAX as u64) + 777;
        for &v in &[0u64, SMALL_MAX as u64, above_small, above_i64_max, u64::MAX] {
            let w = crate::beam_ops::alloc_u64_gc(&mut env, v);
            assert_eq!(read_word_u64(env.heap, w), v);
        }

        let classes = BreakClasses {
            call_memory: true,
            call_time: true,
            ..BreakClasses::default()
        };
        let matched = cs.set_breakpoints(
            &BreakpointChange {
                session: None,
                classes,
                op: BreakOp::Set,
                spec: TraceMatch::always(),
                meta_tracer: RawWord::nil(),
            },
            Some(1),
            Some(2),
            Some(0),
        );
        assert_eq!(matched, 1);
        let bp = cs
            .session_breakpoint(None, 1, 2, 0)
            .flatten()
            .expect("session breakpoint");
        let mem_prof = bp.call_memory.as_ref().expect("call_memory profile");
        mem_prof.accumulate(self_pid, above_small, above_i64_max);
        let mem_list = profile_term(&mut env, mem_prof, true);
        let rows = crate::beam_ops::unpack_proper_list(env.heap, mem_list).expect("memory list");
        assert_eq!(rows.len(), 1);
        let elems = env
            .heap
            .with_turn_read(rows[0], |r, bw| {
                Some([
                    r.tuple_element_1based(bw, 1)?.raw(),
                    r.tuple_element_1based(bw, 2)?.raw(),
                    r.tuple_element_1based(bw, 3)?.raw(),
                ])
            })
            .flatten()
            .expect("memory profile tuple");
        assert_eq!(elems[0], self_pid);
        assert_eq!(read_word_u64(env.heap, elems[1]), above_small);
        assert_eq!(read_word_u64(env.heap, elems[2]), above_i64_max);

        let time_prof = bp.call_time.as_ref().expect("call_time profile");
        let total_ns = above_i64_max;
        time_prof.accumulate(self_pid, above_i64_max, total_ns);
        let time_list = profile_term(&mut env, time_prof, false);
        let trows = crate::beam_ops::unpack_proper_list(env.heap, time_list).expect("time list");
        assert_eq!(trows.len(), 1);
        let telems = env
            .heap
            .with_turn_read(trows[0], |r, bw| {
                Some([
                    r.tuple_element_1based(bw, 1)?.raw(),
                    r.tuple_element_1based(bw, 2)?.raw(),
                    r.tuple_element_1based(bw, 3)?.raw(),
                    r.tuple_element_1based(bw, 4)?.raw(),
                ])
            })
            .flatten()
            .expect("time profile tuple");
        let expected_us = total_ns / 1_000;
        assert_eq!(telems[0], self_pid);
        assert_eq!(read_word_u64(env.heap, telems[1]), above_i64_max);
        assert_eq!(read_word_u64(env.heap, telems[2]), expected_us / 1_000_000);
        assert_eq!(read_word_u64(env.heap, telems[3]), expected_us % 1_000_000);
    }

    #[test]
    fn unwind_exception_traces_restores_profiler_cursors_and_charges_work() {
        use dreamvm_core_actor::{
            ColdSuspendedState, LocalTimerWheel, MailboxQueue, ProfileCursor, ReturnHookAction,
            ReturnTraceHook, XRegFile, actor_trace_flags,
        };
        use dreamvm_core_code::{
            CatchFrame, CatchKind, CodeModule, CodeServer, FunctionDesc, Insn, NUM_F_REGS,
            breakpoints::{BreakClasses, BreakOp, BreakpointChange, TraceMatch},
        };
        use dreamvm_core_heap::{Code, OriginAlloc, RegionOwner};
        use dreamvm_core_word::{ATOM_ERROR, AtomTable, RawWord};

        let atoms = AtomTable::with_bootstrap();
        let mod_a = atoms.intern("prof_unwind_mod");
        let outer_a = atoms.intern("outer");
        let inner_a = atoms.intern("inner");
        let mut m = CodeModule::new(mod_a, &[Insn::ret(0)], [], &[], 0);
        let mut funcs: Vec<FunctionDesc, OriginAlloc<Code>> = Vec::new_in(OriginAlloc::new());
        funcs.push(FunctionDesc {
            fun_atom: outer_a,
            arity: 0,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        });
        funcs.push(FunctionDesc {
            fun_atom: inner_a,
            arity: 0,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        });
        m.functions = funcs.into_boxed_slice();
        let mut cs = CodeServer::new();
        let _ = cs.register_module(m);
        let mod_id = cs.active_id_of(mod_a).expect("registered module id");
        let classes = BreakClasses {
            call_memory: true,
            call_time: true,
            ..BreakClasses::default()
        };
        assert_eq!(
            cs.set_breakpoints(
                &BreakpointChange {
                    session: None,
                    classes,
                    op: BreakOp::Set,
                    spec: TraceMatch::always(),
                    meta_tracer: RawWord::nil(),
                },
                Some(mod_a),
                None,
                None,
            ),
            2
        );

        let self_pid = RawWord::local_pid(0, 1, 9);
        let outer_mfa = (mod_a, outer_a, 0u8);
        let inner_mfa = (mod_a, inner_a, 0u8);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut heap = RegionOwner::with_capacity(256, 0);
        let mut gc_reds = 0u32;
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut active_mod_id = mod_id;
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        catch_frames.push(CatchFrame {
            handler_pc: 0,
            y_stack_depth: 0,
            call_depth: 1,
            mod_id,
            kind: CatchKind::StructuredTry,
        });
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_box = ColdSuspendedState::new_empty();
        let mut gates = 0u32;
        let tracer_pid = RawWord::local_pid(0, 1, 2);
        dreamvm_core_actor::apply_trace_flags(
            &mut gates,
            &mut cold_box,
            None,
            true,
            actor_trace_flags::TF_CALL,
            Some(tracer_pid),
            tracer_pid,
        );
        let mem_mark_before = heap.allocated_words();
        cold_box.call_memory_cursors.push(ProfileCursor {
            session: None,
            current: Some(inner_mfa),
            mark: mem_mark_before,
        });
        cold_box.call_time_cursors.push(ProfileCursor {
            session: None,
            current: Some(inner_mfa),
            mark: profile_clock_ns().saturating_sub(50_000),
        });
        cold_box.return_trace_frames.push(ReturnTraceHook {
            session: None,
            call_depth: 2,
            action: ReturnHookAction::Profile {
                time: true,
                memory: true,
                resume: Some(outer_mfa),
            },
        });
        // Allocate some words inside `inner` before raising.
        let _ = heap.alloc_young(32);
        let mut cold_suspended = Some(cold_box);
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut y_mark = 0usize;
        let mut ic_table = [];
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reds,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: cs.get_by_id(mod_id).unwrap(),
            active_mod_id: &mut active_mod_id,
            code_server: Some(&cs),
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut y_mark,
            ic_table: &mut ic_table,
        };

        let reason = RawWord::atom(atoms.intern("kaboom"));
        let unwound = unwind_exception_traces(&mut env, None, ATOM_ERROR, reason);
        assert_eq!(unwound, reason);

        let cold = env.cold_suspended.as_ref().expect("cold state");
        assert!(cold.return_trace_frames.is_empty());
        assert_eq!(cold.call_memory_cursors[0].current, Some(outer_mfa));
        assert_eq!(cold.call_time_cursors[0].current, Some(outer_mfa));

        let inner_bp = cs
            .session_breakpoint(None, mod_a, inner_a, 0)
            .flatten()
            .expect("inner bp");
        let mem_rows = inner_bp.call_memory.as_ref().unwrap().entries();
        assert_eq!(mem_rows.len(), 1);
        assert!(
            mem_rows[0].total >= 32,
            "inner must be charged its pre-exception allocated words, got {}",
            mem_rows[0].total
        );
        let time_rows = inner_bp.call_time.as_ref().unwrap().entries();
        assert_eq!(time_rows.len(), 1);
        assert!(
            time_rows[0].total > 0,
            "inner must be charged its pre-exception elapsed time"
        );
    }

    #[test]
    fn implicit_badarith_unwinds_call_time_and_call_memory_across_same_depth_calls() {
        use dreamvm_core_code::beam_loader::load_beam_module;
        use dreamvm_core_word::ATOM_OK;
        use dreamvm_test_toolchain::{OtpInstallation, output_bounded};
        use std::process::Command;
        use std::time::Duration;

        let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
        let dir = std::env::temp_dir().join(format!(
            "dreamvm_implicit_badarith_prof_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp erl dir");

        let mod_name = "implicit_div_profile_probe";
        let erl_path = dir.join(format!("{mod_name}.erl"));
        let src = r#"-module(implicit_div_profile_probe).
-export([run/0, outer/0, div_callee/1, ok_callee/1, zero/1]).

run() ->
    erlang:trace_pattern({?MODULE, outer, 0}, true, [call_time, call_memory]),
    erlang:trace_pattern({?MODULE, div_callee, 1}, true, [call_time, call_memory]),
    erlang:trace_pattern({?MODULE, ok_callee, 1}, true, [call_time, call_memory]),
    erlang:trace(self(), true, [call]),
    {caught_badarith, {ok, 513}, 50} = outer(),
    erlang:trace(self(), false, [call]),
    receive stop -> ok end.

outer() ->
    Caught = try div_callee(zero(0)) of
        V -> {unexpected, V}
    catch
        error:badarith -> caught_badarith
    end,
    Pad = erlang:make_tuple(512, Caught),
    Second = ok_callee(tuple_size(Pad)),
    Third = div_callee(2),
    {Caught, Second, Third}.

zero(X) -> X.

div_callee(D) ->
    _ = {D, a},
    100 div D.

ok_callee(N) ->
    {ok, N + 1}.
"#;
        std::fs::write(&erl_path, src).expect("write probe .erl");
        let otp = OtpInstallation::discover().expect("pinned OTP installation required");
        otp.require_canonical_beam()
            .expect("canonical C BEAM required");
        let erlc = otp.executable("erlc").expect("erlc");
        let out = output_bounded(
            Command::new(erlc)
                .args([
                    "+deterministic",
                    "+no_inline",
                    "-o",
                    dir.to_str().unwrap(),
                    erl_path.to_str().unwrap(),
                ])
                .env("ERL_CRASH_DUMP", "/dev/null"),
            Duration::from_secs(15),
        );
        assert!(out.status.success(), "erlc failed: {out:?}");
        let beam_bytes =
            std::fs::read(dir.join(format!("{mod_name}.beam"))).expect("read compiled .beam");
        let _ = std::fs::remove_dir_all(&dir);

        let mut sim = crate::SimCluster::new(1, 0xBAD0_D170);
        let module = load_beam_module(&beam_bytes, &sim.atoms).expect("load .beam");
        sim.load_beam_module(module, 1_000, 64)
            .expect("register probe module");
        let pid = sim.spawn_beam_mfa(mod_name, "run", &[]);
        sim.run_until_quiescent(64, 5_000);

        let (sched, _, slot_idx) = pid.as_pid().expect("worker pid");
        {
            let actor = sim.shards[sched as usize].slots[slot_idx as usize]
                .as_ref()
                .expect("parked worker actor");
            let cold = actor.exec.cold_suspended.as_ref().expect("cold state");
            assert!(
                cold.return_trace_frames.is_empty(),
                "implicit badarith and subsequent same-depth calls must leave 0 stale frames"
            );
            assert_eq!(cold.call_time_cursors[0].current, None);
            assert_eq!(cold.call_memory_cursors[0].current, None);
        }

        let mod_a = sim.atoms.lookup(mod_name).expect("mod atom");
        let outer_a = sim.atoms.lookup("outer").expect("outer atom");
        let div_a = sim.atoms.lookup("div_callee").expect("div_callee atom");
        let ok_a = sim.atoms.lookup("ok_callee").expect("ok_callee atom");

        let outer_bp = sim
            .code_server
            .session_breakpoint(None, mod_a, outer_a, 0)
            .flatten()
            .expect("outer bp");
        let div_bp = sim
            .code_server
            .session_breakpoint(None, mod_a, div_a, 1)
            .flatten()
            .expect("div_callee bp");
        let ok_bp = sim
            .code_server
            .session_breakpoint(None, mod_a, ok_a, 1)
            .flatten()
            .expect("ok_callee bp");

        let outer_mem = outer_bp.call_memory.as_ref().unwrap().entries();
        assert_eq!(outer_mem.len(), 1);
        assert_eq!(outer_mem[0].calls, 1);
        assert!(
            outer_mem[0].total >= 513,
            "outer/0 must own its post-catch 512-element tuple allocation, got {}",
            outer_mem[0].total
        );
        assert_eq!(outer_bp.call_time.as_ref().unwrap().entries()[0].calls, 1);

        let div_mem = div_bp.call_memory.as_ref().unwrap().entries();
        assert_eq!(div_mem.len(), 1);
        assert_eq!(div_mem[0].calls, 2);
        assert!(
            div_mem[0].total < 400,
            "div_callee/1 must not be charged outer/0's 513-word post-catch allocation, got {}",
            div_mem[0].total
        );
        assert_eq!(div_bp.call_time.as_ref().unwrap().entries()[0].calls, 2);

        let ok_mem = ok_bp.call_memory.as_ref().unwrap().entries();
        assert_eq!(ok_mem.len(), 1);
        assert_eq!(ok_mem[0].calls, 1);
        assert!(ok_mem[0].total >= 3);
        assert_eq!(ok_bp.call_time.as_ref().unwrap().entries()[0].calls, 1);

        let stop_atom = sim.atoms.intern("stop");
        assert!(sim.send_external(
            pid,
            dreamvm_core_actor::DetachedTerm::immediate(RawWord::atom(stop_atom))
        ));
        sim.run_until_quiescent(64, 5_000);
        assert_eq!(
            sim.completed_record(pid)
                .and_then(|r| r.normal_return)
                .and_then(|d| d.as_atom()),
            Some(ATOM_OK)
        );
    }
}

#[cfg(test)]
mod session_publication_tests {
    use super::*;
    use dreamvm_core_actor::{LocalTimerWheel, MailboxQueue, PidSlotDirectory, XRegFile};
    use dreamvm_core_code::{CodeModule, NUM_F_REGS};
    use dreamvm_core_heap::{MaxHeapSize, OriginAlloc};
    use dreamvm_core_word::AtomTable;

    /// Runs `check` as a BIF on a process of a fresh directory.
    fn with_kernel_env(
        check: impl FnOnce(&mut InterpTurnEnv<'_, '_>, &mut KernelTurnCtx<'_>, &PidSlotDirectory),
    ) {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, self_pid, _) = dir.reserve_pid_local_or_round_robin(0);
        let mut heap = RegionOwner::with_capacity(256, 0);
        let module = CodeModule::new(1, &[], vec![], &[], 0);
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut active_mod_id = 0u32;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];
        let mut gates = 0u32;
        let mut trap_exit = false;
        let mut links = Vec::new_in(OriginAlloc::new());
        let mut events = Vec::new();
        let mut env = InterpTurnEnv {
            self_pid,
            raising_bif: None,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reductions,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: &module,
            active_mod_id: &mut active_mod_id,
            code_server: None,
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut young_stack_watermark,
            ic_table: &mut ic_table,
        };
        let mut kctx = KernelTurnCtx {
            dir: &dir,
            events: &mut events,
            terminate_self: None,
            trap_exit: &mut trap_exit,
            links: &mut links,
            monitored_by: &[],
            gates: &mut gates,
            default_young_cap: 256,
            default_old_cap: 0,
            total_reds_base: 0,
            turn_budget: 4000,
            answering_for_rust_home: false,
        };
        check(&mut env, &mut kctx, &dir);
    }

    #[test]
    fn event_pattern_for_a_session_destroyed_since_lookup_is_rejected() {
        with_kernel_env(|env, kctx, _| {
            let send = RawWord::atom(env.atoms.unwrap().intern("send"));
            let (on, no_flags) = (RawWord::atom(ATOM_TRUE), RawWord::nil());
            env.regs[..4].copy_from_slice(&[RawWord::nil(), send, on, no_flags]);
            // No session has this weak id: it vanished after the handle was looked up.
            let gone = eval_event_pattern(env, kctx, 0, 4000, Some(404), send, on, no_flags);
            assert!(gone.is_err(), "reported a change to a session that is gone");
            // The legacy session is always there to publish to.
            let legacy = eval_event_pattern(env, kctx, 0, 4000, None, send, on, no_flags);
            assert_eq!(legacy.ok(), Some(RawWord::small(1)));
        });
    }

    #[test]
    fn max_heap_default_inherits_flags_from_the_value_it_replaces() {
        let cs = dreamvm_core_code::CodeServer::new();
        let first = MaxHeapSize {
            size: 1_000,
            kill: false,
            ..MaxHeapSize::DEFAULT
        };
        cs.max_heap_size
            .store(first.pack(), core::sync::atomic::Ordering::Release);
        // A writer lands between the setter's derivation attempts: the integer form
        // must inherit from what it finally replaces, and answer that same value.
        let raced = MaxHeapSize {
            size: 2_000,
            kill: true,
            ..MaxHeapSize::DEFAULT
        };
        let raced_once = core::cell::Cell::new(false);
        let prev = replace_system_max_heap(&cs, |current| {
            if !raced_once.replace(true) {
                cs.max_heap_size
                    .store(raced.pack(), core::sync::atomic::Ordering::Release);
            }
            Some(MaxHeapSize {
                size: 3_000,
                ..current
            })
        });
        assert_eq!(prev, Some(raced), "the value answered is the one replaced");
        let now = MaxHeapSize::unpack(cs.max_heap_size.load(core::sync::atomic::Ordering::Acquire));
        assert_eq!(
            now,
            MaxHeapSize {
                size: 3_000,
                ..raced
            },
            "the new size inherits the replaced value's flags"
        );
        let rejected = replace_system_max_heap(&cs, |_| None);
        assert_eq!(rejected, None);
        assert_eq!(
            MaxHeapSize::unpack(cs.max_heap_size.load(core::sync::atomic::Ordering::Acquire)),
            now
        );
    }
}

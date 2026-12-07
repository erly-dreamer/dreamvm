//! System monitors, system profiles, dynamic trace sessions, and
//! `erlang:trace_delivered/1` (`erts/emulator/beam/erl_bif_trace.c`).
//!
//! Settings live in the VM's [`TraceRegistry`](dreamvm_core_actor::trace_registry::TraceRegistry). This module parses and renders them
//! exactly as OTP does: `system_monitor_make_list` and `system_profile_get` rebuild
//! option lists in a fixed order, thresholds are clamped by `term_to_limit`, and a
//! rejected option list leaves the previous settings untouched.

use dreamvm_core_actor::kernel::PidSlotDirectory;
use dreamvm_core_actor::system_monitor::{GcEvent, MsgqCrossing};
use dreamvm_core_actor::trace_registry::{
    DestroyOutcome, ProfileTimestamp, SessionTracer, ShardControl, SystemMonitorSpec,
    SystemProfileSpec, TraceDeliveredBarrier,
};
use dreamvm_core_actor::{
    DetachedTerm, MailboxQueue, SignalEnvelope, TurnOutcome, alloc_kernel_ref_id, read_local_ref_id,
};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, RawWord,
};

use crate::beam_ops::{
    alloc_cons_gc, alloc_tuple_gc, raise_bif_error_with_frame, raise_bif_error_with_info,
    unpack_proper_list,
};
use crate::cluster::{KernelTurnCtx, alloc_local_ref_gc, tuple2_elements as tuple2};
use crate::emulator_log::Scratch;
use crate::interp::InterpTurnEnv;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// Evaluates the system monitor, system profile, trace session, and `trace_delivered`
/// BIFs, or returns `None` for any other function.
pub fn try_eval(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    mod_name: &str,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let atoms = env.atoms?;
    let result = match (mod_name, fname, arity) {
        ("erlang", "trace_delivered", 1) => trace_delivered(env, kctx, pc, reds, atoms),
        ("erlang", "system_profile", 0) => Ok(profile_term(env, atoms, &current_profile(kctx))),
        ("erlang", "system_profile", 2) => system_profile(env, kctx, pc, reds, atoms),
        ("erts_internal", "system_monitor", 1) => system_monitor_get(env, kctx, pc, reds, atoms),
        ("erts_internal", "system_monitor", 3) => system_monitor_set(env, kctx, pc, reds, atoms),
        ("erts_internal", "trace_session_create", 3) => session_create(env, kctx, pc, reds, atoms),
        ("erts_internal", "trace_session_destroy", 1) => {
            session_destroy(env, kctx, pc, reds, atoms)
        }
        _ => return None,
    };
    Some(result)
}

fn badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
    module: &str,
    fname: &str,
    args: &[RawWord],
) -> BifResult {
    Err(raise_bif_error_with_frame(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        atoms.intern(module),
        atoms.intern(fname),
        args,
        Some("erl_erts_errors"),
    ))
}

/// `erlang:trace_delivered/1` (`trace_delivered_1`): a fresh reference, then
/// `{trace_delivered, Tracee, Ref}` once every scheduler has finished the turns it
/// was running, so every trace message produced before the call has been routed.
fn trace_delivered(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let tracee = env.regs[0];
    if tracee.as_atom() != Some(atoms.intern("all")) && tracee.as_pid().is_none() {
        return badarg(env, pc, reds, atoms, "erlang", "trace_delivered", &[tracee]);
    }
    let ref_w = alloc_local_ref_gc(env, alloc_kernel_ref_id());
    env.saved_words.push(ref_w);
    let reply = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(atoms.intern("trace_delivered")),
            tracee,
            ref_w,
        ],
    );
    let ref_w = env.saved_words.pop().unwrap_or(ref_w);
    let reply = DetachedTerm::from_owner(env.heap, reply);
    let shards = &kctx.dir.shards;
    let barrier = TraceDeliveredBarrier::new(shards.len() as u32, env.self_pid, reply);
    for shard in shards {
        shard.post_control(ShardControl::TraceDelivered(barrier.clone()));
    }
    Ok(ref_w)
}

/// Answers one scheduler's share of a trace-delivered barrier.
pub fn acknowledge_trace_delivered(
    dir: &dreamvm_core_actor::PidSlotDirectory,
    barrier: &TraceDeliveredBarrier,
) {
    if let Some(reply) = barrier.acknowledge() {
        let _ = dir.send_signal(
            barrier.requester,
            dreamvm_core_actor::SignalEnvelope::Message {
                from: barrier.requester,
                payload: reply,
            },
        );
    }
}

// ---------------------------------------------------------------------------
// System monitor
// ---------------------------------------------------------------------------

/// Which session a `system_monitor` call addresses.
enum MonitorSession {
    Legacy,
    Dynamic { name_atom: u32, weak_id: i64 },
}

/// `term_to_session`: `legacy`, a strong `{Ref, {Name, WeakId}}` handle, or a weak
/// `{Name, WeakId}` handle of a live session.
fn parse_session(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    atoms: &AtomTable,
    term: RawWord,
    allow_legacy: bool,
) -> Option<MonitorSession> {
    if allow_legacy && term.as_atom() == Some(atoms.intern("legacy")) {
        return Some(MonitorSession::Legacy);
    }
    let [first, second] = tuple2(env.heap, term)?;
    let (handle_ref, name, weak) = match (first.as_atom(), second.as_small()) {
        (Some(name), Some(weak)) => (None, name, weak),
        _ => {
            let ref_id = read_local_ref_id(env.heap, first)?;
            let [name, weak] = tuple2(env.heap, second)?;
            (Some(ref_id), name.as_atom()?, weak.as_small()?)
        }
    };
    let registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let session = registry
        .sessions
        .iter()
        .find(|s| s.name_atom == name && s.weak_id == weak)?;
    if handle_ref.is_some_and(|r| r != session.handle_ref) {
        return None;
    }
    Some(MonitorSession::Dynamic {
        name_atom: name,
        weak_id: weak,
    })
}

/// A live dynamic session's weak id and local tracer, from a strong or weak handle.
pub(crate) fn lookup_session(
    env: &InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    handle: RawWord,
) -> Option<(i64, Option<RawWord>)> {
    let atoms = env.atoms?;
    let MonitorSession::Dynamic { name_atom, weak_id } =
        parse_session(env, kctx, atoms, handle, false)?
    else {
        return None;
    };
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tracer = registry.session_mut(name_atom, weak_id)?.tracer.clone();
    drop(registry);
    let tracer = match tracer {
        SessionTracer::Local(tr) => Some(tr),
        SessionTracer::None => None,
        // A `{Module, State}` session tracer is a tracer module of the session.
        SessionTracer::Module(term) => {
            let mut scratch = dreamvm_core_heap::RegionOwner::with_capacity(64, 0);
            let tuple = term.materialize_into(&mut scratch);
            let (module, state) = scratch
                .with_turn_read(tuple, |read, bw| {
                    Some((
                        read.tuple_element_1based(bw, 1)?.as_atom()?,
                        read.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten()?;
            let state = DetachedTerm::from_owner(&mut scratch, state);
            Some(crate::tracer_module::intern(
                kctx.dir,
                Some(weak_id),
                false,
                module,
                state,
            )?)
        }
    };
    Some((weak_id, tracer))
}

fn monitor_spec(kctx: &KernelTurnCtx<'_>, session: &MonitorSession) -> Option<SystemMonitorSpec> {
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match session {
        MonitorSession::Legacy => Some(registry.legacy_monitor.clone()),
        MonitorSession::Dynamic { name_atom, weak_id } => registry
            .session_mut(*name_atom, *weak_id)
            .map(|s| s.monitor.clone()),
    }
}

/// `erts_internal:system_monitor/1` (`erts_internal_system_monitor_1`).
fn system_monitor_get(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let arg = env.regs[0];
    let spec = parse_session(env, kctx, atoms, arg, true).and_then(|s| monitor_spec(kctx, &s));
    match spec {
        Some(spec) => Ok(monitor_term(env, atoms, &spec)),
        None => badarg(
            env,
            pc,
            reds,
            atoms,
            "erts_internal",
            "system_monitor",
            &[arg],
        ),
    }
}

/// `erts_internal:system_monitor/3` (`system_monitor`): the legacy session takes the
/// list as its complete new state; a dynamic session applies it as a diff and
/// reports to its tracer.
fn system_monitor_set(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let args = [env.regs[0], env.regs[1], env.regs[2]];
    let [session_w, monitor_pid, list] = args;
    let fail = |env: &mut InterpTurnEnv<'_, '_>| {
        badarg(
            env,
            pc,
            reds,
            atoms,
            "erts_internal",
            "system_monitor",
            &args,
        )
    };
    let Some(session) = parse_session(env, kctx, atoms, session_w, true) else {
        return fail(env);
    };
    let Some(items) = unpack_proper_list(env.heap, list) else {
        return fail(env);
    };
    let Some(prev) = monitor_spec(kctx, &session) else {
        return fail(env);
    };
    let (mut want, reply) = match &session {
        MonitorSession::Legacy => {
            let reply = monitor_term(env, atoms, &prev);
            if monitor_pid == RawWord::atom(ATOM_UNDEFINED) || items.is_empty() {
                store_monitor(kctx, &session, SystemMonitorSpec::default());
                return Ok(reply);
            }
            if monitor_pid.as_pid().is_none()
                || (monitor_pid != env.self_pid && !kctx.dir.is_alive(monitor_pid))
            {
                return fail(env);
            }
            (
                SystemMonitorSpec {
                    receiver: Some(monitor_pid),
                    ..SystemMonitorSpec::default()
                },
                reply,
            )
        }
        MonitorSession::Dynamic { name_atom, weak_id } => {
            let tracer = {
                let mut registry = kctx
                    .dir
                    .trace_registry
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                registry
                    .session_mut(*name_atom, *weak_id)
                    .map(|s| s.tracer.clone())
            };
            let Some(SessionTracer::Local(tracer)) = tracer else {
                return fail(env);
            };
            if tracer.as_pid().is_none() || monitor_pid.as_atom() != Some(atoms.intern("session")) {
                return fail(env);
            }
            (
                SystemMonitorSpec {
                    receiver: Some(tracer),
                    ..prev
                },
                RawWord::atom(ATOM_OK),
            )
        }
    };
    for item in items {
        if apply_monitor_option(env.heap, atoms, item, &mut want).is_none() {
            return fail(env);
        }
    }
    store_monitor(kctx, &session, want);
    Ok(reply)
}

fn store_monitor(kctx: &KernelTurnCtx<'_>, session: &MonitorSession, mut spec: SystemMonitorSpec) {
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let slot = match session {
        MonitorSession::Legacy => Some(&mut registry.legacy_monitor),
        MonitorSession::Dynamic { name_atom, weak_id } => registry
            .session_mut(*name_atom, *weak_id)
            .map(|s| &mut s.monitor),
    };
    if let Some(slot) = slot {
        spec.rebind_msgq(slot);
        *slot = spec;
    }
    kctx.dir.monitor_flags.publish(&registry);
}

/// One element of a system monitor option list. An atom `Opt` means `{Opt, true}`.
fn apply_monitor_option(
    heap: &RegionOwner,
    atoms: &AtomTable,
    item: RawWord,
    want: &mut SystemMonitorSpec,
) -> Option<()> {
    let (key, value) = match item.as_atom() {
        Some(key) => (key, RawWord::atom(ATOM_TRUE)),
        None => {
            let [key, value] = tuple2(heap, item)?;
            (key.as_atom()?, value)
        }
    };
    let name = atoms.resolve(key)?;
    match name.as_str() {
        "long_gc" => want.long_gc = limit(value, 1)?,
        "long_schedule" => want.long_schedule = limit(value, 1)?,
        // 16 Kword is not an unnatural heap size (`system_monitor`).
        "large_heap" => want.large_heap = limit(value, 16_384)?,
        "long_message_queue" => {
            if value == RawWord::atom(ATOM_FALSE) {
                want.long_message_queue = None;
            } else {
                let [off, on] = tuple2(heap, value)?;
                let off = u64::try_from(off.as_small()?).ok()?;
                let on = limit(on, 0)?;
                if on == 0 || off >= on {
                    return None;
                }
                want.long_message_queue = Some((off, on));
            }
        }
        "busy_port" => want.busy_port = boolean(value)?,
        "busy_dist_port" => want.busy_dist_port = boolean(value)?,
        _ => return None,
    }
    Some(())
}

/// `term_to_limit`: `false` is off (`0`); an integer is clamped up to `min`.
fn limit(value: RawWord, min: u64) -> Option<u64> {
    if value == RawWord::atom(ATOM_FALSE) {
        return Some(0);
    }
    let n = u64::try_from(value.as_small()?).ok()?;
    Some(n.max(min))
}

fn boolean(value: RawWord) -> Option<bool> {
    if value == RawWord::atom(ATOM_TRUE) {
        Some(true)
    } else if value == RawWord::atom(ATOM_FALSE) {
        Some(false)
    } else {
        None
    }
}

/// `system_monitor_get`: `undefined`, or `{Receiver, Options}` in OTP's fixed order.
fn monitor_term(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    spec: &SystemMonitorSpec,
) -> RawWord {
    let Some(receiver) = spec.receiver else {
        return RawWord::atom(ATOM_UNDEFINED);
    };
    let base = env.saved_words.len();
    env.saved_words.push(RawWord::nil());
    let push = |env: &mut InterpTurnEnv<'_, '_>, item: RawWord| {
        let tail = env.saved_words[base];
        env.saved_words[base] = alloc_cons_gc(env, item, tail);
    };
    if let Some((off, on)) = spec.long_message_queue {
        let off_w = crate::beam_ops::alloc_u64_gc(env, off);
        env.saved_words.push(off_w);
        let on_w = crate::beam_ops::alloc_u64_gc(env, on);
        let off_w = env.saved_words.pop().unwrap_or(off_w);
        let inner = alloc_tuple_gc(env, &[off_w, on_w]);
        let t = alloc_tuple_gc(
            env,
            &[RawWord::atom(atoms.intern("long_message_queue")), inner],
        );
        push(env, t);
    }
    for (name, value) in [
        ("long_gc", spec.long_gc),
        ("long_schedule", spec.long_schedule),
        ("large_heap", spec.large_heap),
    ] {
        if value != 0 {
            let value_w = crate::beam_ops::alloc_u64_gc(env, value);
            let t = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern(name)), value_w]);
            push(env, t);
        }
    }
    if spec.busy_port {
        push(env, RawWord::atom(atoms.intern("busy_port")));
    }
    if spec.busy_dist_port {
        push(env, RawWord::atom(atoms.intern("busy_dist_port")));
    }
    let list = env.saved_words[base];
    env.saved_words.truncate(base);
    alloc_tuple_gc(env, &[receiver, list])
}

// ---------------------------------------------------------------------------
// System monitor events
// ---------------------------------------------------------------------------

/// Sends `message` to each `receiver` on behalf of `pid`. OTP's system message
/// dispatcher drops an event a monitor would receive about itself
/// (`sys_msg_dispatcher_func`, erl_trace.c).
fn send_monitor_event(
    dir: &PidSlotDirectory,
    pid: RawWord,
    receivers: Vec<RawWord>,
    message: DetachedTerm,
) {
    for receiver in receivers.into_iter().filter(|&r| r != pid) {
        let _ = dir.send_signal(
            receiver,
            SignalEnvelope::Message {
                from: pid,
                payload: message.clone(),
            },
        );
    }
}

/// The receivers of every session whose monitor `wants` the event.
fn monitor_receivers(
    dir: &PidSlotDirectory,
    wants: impl Fn(Option<i64>, &SystemMonitorSpec) -> bool,
) -> Vec<RawWord> {
    let registry = dir.trace_registry.lock().unwrap_or_else(|e| e.into_inner());
    registry
        .monitor_specs()
        .filter(|&(session, spec)| wants(session, spec))
        .filter_map(|(_, spec)| spec.receiver)
        .collect()
}

/// `{monitor, Pid, Kind, Info}`, built on `scratch`.
fn monitor_message(
    scratch: Scratch,
    atoms: &AtomTable,
    pid: RawWord,
    kind: &str,
    info: RawWord,
) -> DetachedTerm {
    let mut scratch = scratch;
    let message = scratch.tuple(&[
        RawWord::atom(atoms.intern("monitor")),
        pid,
        RawWord::atom(atoms.intern(kind)),
        info,
    ]);
    scratch.detach(message)
}

/// `[{Key, Value}, ...]` on `scratch`.
fn property_list(scratch: &mut Scratch, atoms: &AtomTable, pairs: &[(&str, RawWord)]) -> RawWord {
    let items: Vec<RawWord> = pairs
        .iter()
        .map(|&(key, value)| scratch.tuple(&[RawWord::atom(atoms.intern(key)), value]))
        .collect();
    scratch.list(&items)
}

/// Reports a collection past a system monitor limit to each session it passed:
/// `long_gc` with its time first, then `large_heap` (`monitor_long_gc` and
/// `monitor_large_heap`, erl_trace.c). A session's limit is passed by a time or
/// size strictly above it.
pub(crate) fn report_gc_event(dir: &PidSlotDirectory, atoms: &AtomTable, event: &GcEvent) {
    const SIZE_KEYS: [&str; 6] = [
        "old_heap_block_size",
        "heap_block_size",
        "mbuf_size",
        "stack_size",
        "old_heap_size",
        "heap_size",
    ];
    if let Some(ms) = event.long_gc {
        let receivers = monitor_receivers(dir, |_, m| m.long_gc != 0 && ms > m.long_gc);
        if !receivers.is_empty() {
            let mut scratch = Scratch::new();
            let timeout_w = scratch.u64(ms);
            let mut pairs = Vec::with_capacity(SIZE_KEYS.len() + 1);
            pairs.push(("timeout", timeout_w));
            for (k, v) in SIZE_KEYS.into_iter().zip(event.sizes) {
                pairs.push((k, scratch.u64(v)));
            }
            let info = property_list(&mut scratch, atoms, &pairs);
            let message = monitor_message(scratch, atoms, event.pid, "long_gc", info);
            send_monitor_event(dir, event.pid, receivers, message);
        }
    }
    if let Some(words) = event.large_heap {
        let receivers = monitor_receivers(dir, |_, m| m.large_heap != 0 && words > m.large_heap);
        if !receivers.is_empty() {
            let mut scratch = Scratch::new();
            let pairs: Vec<_> = SIZE_KEYS
                .into_iter()
                .zip(event.sizes)
                .map(|(k, v)| (k, scratch.u64(v)))
                .collect();
            let info = property_list(&mut scratch, atoms, &pairs);
            let message = monitor_message(scratch, atoms, event.pid, "large_heap", info);
            send_monitor_event(dir, event.pid, receivers, message);
        }
    }
}

/// A function's module and name atoms and its arity.
pub(crate) type Mfa = (u32, u32, u32);

/// Reports a turn of `ms` milliseconds to each session whose `long_schedule`
/// limit it passed: `{monitor, Pid, long_schedule, [{timeout, Ms}, {in, In},
/// {out, Out}]}`, where `In` and `Out` are the `{M, F, A}` the process was
/// scheduled in and out at, or `undefined` (`monitor_long_schedule_proc`,
/// erl_trace.c).
pub(crate) fn report_long_schedule(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    pid: RawWord,
    ms: u64,
    mfas: [Option<Mfa>; 2],
) {
    let receivers = monitor_receivers(dir, |_, m| m.long_schedule != 0 && ms > m.long_schedule);
    if receivers.is_empty() {
        return;
    }
    let mut scratch = Scratch::new();
    let [in_mfa, out_mfa] = mfas.map(|mfa| match mfa {
        Some((m, f, a)) => scratch.tuple(&[
            RawWord::atom(m),
            RawWord::atom(f),
            RawWord::small(i64::from(a)),
        ]),
        None => RawWord::atom(ATOM_UNDEFINED),
    });
    let timeout_w = scratch.u64(ms);
    let info = property_list(
        &mut scratch,
        atoms,
        &[("timeout", timeout_w), ("in", in_mfa), ("out", out_mfa)],
    );
    let message = monitor_message(scratch, atoms, pid, "long_schedule", info);
    send_monitor_event(dir, pid, receivers, message);
}

/// Points `mailbox`'s `long_message_queue` watch at the current limits, as a
/// process scheduled in re-reads them (`erts_schedule`, erl_process.c).
pub(crate) fn watch_message_queue(dir: &PidSlotDirectory, mailbox: &mut MailboxQueue) {
    if mailbox.msgq_watch_generation() == Some(dir.monitor_flags.generation()) {
        return;
    }
    // Settings are published under the registry lock, so the registrations and
    // the generation read under it belong to one publication.
    let registry = dir.trace_registry.lock().unwrap_or_else(|e| e.into_inner());
    let registrations = registry.long_message_queue_limits();
    let generation = dir.monitor_flags.generation();
    drop(registry);
    mailbox.msgq_watch().reread(generation, &registrations);
}

/// Reports `pid`'s `long_message_queue` crossings to the sessions they were for,
/// `{monitor, Pid, long_message_queue, Long}` (`monitor_generic`, erl_trace.c).
/// A crossing is for the registration that produced it: one whose receiver was
/// replaced or stopped monitoring since is dropped.
pub(crate) fn report_msgq_crossings(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    pid: RawWord,
    crossings: Vec<MsgqCrossing>,
) {
    for crossing in crossings {
        let receivers = monitor_receivers(dir, |session, m| {
            session == crossing.session
                && m.long_message_queue.is_some()
                && m.msgq_registration == crossing.registration
        });
        let long = RawWord::atom(if crossing.long { ATOM_TRUE } else { ATOM_FALSE });
        let message = monitor_message(Scratch::new(), atoms, pid, "long_message_queue", long);
        send_monitor_event(dir, pid, receivers, message);
    }
}

/// An exiting process stops receiving system monitor events
/// (`erts_trace_check_exiting`, erl_trace.c).
pub(crate) fn forget_exiting_monitor(dir: &PidSlotDirectory, pid: RawWord) {
    let mut registry = dir.trace_registry.lock().unwrap_or_else(|e| e.into_inner());
    if registry.forget_monitor_receiver(pid) {
        dir.monitor_flags.publish(&registry);
    }
}

// ---------------------------------------------------------------------------
// System profile
// ---------------------------------------------------------------------------

fn current_profile(kctx: &KernelTurnCtx<'_>) -> Option<SystemProfileSpec> {
    kctx.dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .profile
        .clone()
}

/// `system_profile_get`: `undefined`, or `{Profiler, Options}` with only the four
/// activity flags, in OTP's fixed order.
fn profile_term(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    spec: &Option<SystemProfileSpec>,
) -> RawWord {
    let Some(spec) = spec else {
        return RawWord::atom(ATOM_UNDEFINED);
    };
    let mut list = RawWord::nil();
    for (on, name) in [
        (spec.runnable_ports, "runnable_ports"),
        (spec.runnable_procs, "runnable_procs"),
        (spec.scheduler, "scheduler"),
        (spec.exclusive, "exclusive"),
    ] {
        if on {
            list = alloc_cons_gc(env, RawWord::atom(atoms.intern(name)), list);
        }
    }
    alloc_tuple_gc(env, &[spec.receiver, list])
}

/// `erlang:system_profile/2` (`system_profile_2`).
fn system_profile(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let args = [env.regs[0], env.regs[1]];
    let [profiler, list] = args;
    let prev = current_profile(kctx);
    if profiler == RawWord::atom(ATOM_UNDEFINED) || list.is_nil() {
        let reply = profile_term(env, atoms, &prev);
        set_profile(kctx, None);
        return Ok(reply);
    }
    let profiler_alive = if profiler.as_pid().is_some() {
        profiler == env.self_pid || kctx.dir.is_alive(profiler)
    } else if profiler.as_port().is_some() {
        kctx.dir
            .subsystems()
            .is_some_and(|s| s.is_port_alive(profiler))
    } else {
        false
    };
    let items = unpack_proper_list(env.heap, list);
    let spec = items.filter(|_| profiler_alive).and_then(|items| {
        let mut spec = SystemProfileSpec {
            registration: dreamvm_core_actor::alloc_kernel_ref_id(),
            receiver: profiler,
            exclusive: false,
            scheduler: false,
            runnable_procs: false,
            runnable_ports: false,
            timestamp: ProfileTimestamp::Now,
        };
        for item in items {
            match atoms.resolve(item.as_atom()?)?.as_str() {
                "runnable_procs" => spec.runnable_procs = true,
                "runnable_ports" => spec.runnable_ports = true,
                "exclusive" => spec.exclusive = true,
                "scheduler" => spec.scheduler = true,
                "timestamp" => spec.timestamp = ProfileTimestamp::Now,
                "monotonic_timestamp" => spec.timestamp = ProfileTimestamp::Monotonic,
                "strict_monotonic_timestamp" => {
                    spec.timestamp = ProfileTimestamp::StrictMonotonic;
                }
                _ => return None,
            }
        }
        Some(spec)
    });
    let Some(spec) = spec else {
        return badarg(env, pc, reds, atoms, "erlang", "system_profile", &args);
    };
    let reply = profile_term(env, atoms, &prev);
    set_profile(kctx, Some(spec));
    Ok(reply)
}

fn set_profile(kctx: &KernelTurnCtx<'_>, spec: Option<SystemProfileSpec>) {
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    registry.profile.clone_from(&spec);
    let port_calls = spec.as_ref().is_some_and(|s| {
        s.receiver.as_pid().is_some() && (s.runnable_ports || (s.runnable_procs && s.exclusive))
    });
    kctx.dir
        .profiles_port_calls
        .store(port_calls, std::sync::atomic::Ordering::Relaxed);
    drop(registry);
    for shard in &kctx.dir.shards {
        shard.post_control(ShardControl::Profile(spec.clone()));
    }
}

// ---------------------------------------------------------------------------
// Trace sessions
// ---------------------------------------------------------------------------

/// Parse optional `trace:session_create/3` options (`[]`, `#{budget => {max_queue, N}}`,
/// or `[{budget, {max_queue, N}}]`), returning `Some(max_queue)` on valid options or
/// `None` on invalid options (`badarg`).
fn parse_session_budget_opts(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    opts: RawWord,
) -> Option<Option<u64>> {
    if opts.is_nil() {
        return Some(None);
    }
    let parse_budget_val = |val: RawWord| -> Option<Option<u64>> {
        if val.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("infinity") {
            return Some(None);
        }
        let [tag_w, cap_w] = tuple2(env.heap, val)?;
        if tag_w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() != Some("max_queue") {
            return None;
        }
        let cap = cap_w.as_small().filter(|&n| n > 0)?;
        Some(Some(cap as u64))
    };

    if let Some(pairs) = env
        .heap
        .with_turn_read(opts, |read, _| {
            dreamvm_core_heap::etf_wire::collect_map_pairs_iter(read, opts)
        })
        .and_then(|res| res)
    {
        let mut budget = None;
        for (k, v) in pairs {
            if k.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("budget") {
                budget = parse_budget_val(v)?;
            } else {
                return None;
            }
        }
        return Some(budget);
    }

    if let Some(items) = unpack_proper_list(env.heap, opts) {
        let mut budget = None;
        for item in items {
            let [k, v] = tuple2(env.heap, item)?;
            if k.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("budget") {
                budget = parse_budget_val(v)?;
            } else {
                return None;
            }
        }
        return Some(budget);
    }

    None
}

/// `erts_internal:trace_session_create/3` (`trace_session_create`): returns the
/// strong handle `{Ref, {Name, WeakId}}`.
fn session_create(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let args = [env.regs[0], env.regs[1], env.regs[2]];
    let [name, tracer_w, opts] = args;
    let tracer = if tracer_w == RawWord::atom(ATOM_UNDEFINED) {
        Some(SessionTracer::None)
    } else if tracer_w.as_pid().is_some() || tracer_w.as_port().is_some() {
        Some(SessionTracer::Local(tracer_w))
    } else {
        // `{erl_tracer, Pid | Port}` is the default tracer module sending to a
        // local process or port: the same as naming it, and `trace_info` reads it
        // back as that (`erts_tracer_to_term`).
        let erl_tracer = atoms.intern("erl_tracer");
        tuple2(env.heap, tracer_w)
            .filter(|[module, _]| module.as_atom().is_some())
            .map(|[module, state]| {
                if module.as_atom() == Some(erl_tracer)
                    && (state.as_pid().is_some() || state.as_port().is_some())
                {
                    SessionTracer::Local(state)
                } else {
                    SessionTracer::Module(DetachedTerm::from_owner(env.heap, tracer_w))
                }
            })
    };
    let max_queue = parse_session_budget_opts(env, atoms, opts);
    let (Some(name_atom), Some(tracer), Some(max_queue)) = (name.as_atom(), tracer, max_queue)
    else {
        return badarg(
            env,
            pc,
            reds,
            atoms,
            "erts_internal",
            "trace_session_create",
            &args,
        );
    };
    let ref_id = alloc_kernel_ref_id();
    let weak_id = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .create_session_with_budget(name_atom, ref_id, tracer, max_queue);
    let ref_w = alloc_local_ref_gc(env, ref_id);
    env.saved_words.push(ref_w);
    let weak = alloc_tuple_gc(env, &[name, RawWord::small(weak_id)]);
    let ref_w = env.saved_words.pop().unwrap_or(ref_w);
    Ok(alloc_tuple_gc(env, &[ref_w, weak]))
}

/// `erts_internal:trace_session_destroy/1`: `true` if the handle named a live
/// session, `false` for a strong handle of a session already destroyed, and
/// `badarg` (cause `badopt`) for anything else, a weak handle of a destroyed
/// session or one whose name or reference does not match included.
fn session_destroy(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let arg = env.regs[0];
    let handle = tuple2(env.heap, arg).and_then(|[first, second]| {
        match (first.as_atom(), second.as_small()) {
            (Some(name), Some(weak)) => Some((None, name, weak)),
            _ => {
                let ref_id = read_local_ref_id(env.heap, first)?;
                let [name, weak] = tuple2(env.heap, second)?;
                Some((Some(ref_id), name.as_atom()?, weak.as_small()?))
            }
        }
    });
    let bad_handle = |env: &mut InterpTurnEnv<'_, '_>| {
        Err(raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            atoms.intern("erts_internal"),
            atoms.intern("trace_session_destroy"),
            &[arg],
            Some("erl_erts_errors"),
            Some("badopt"),
        ))
    };
    let Some((handle_ref, name_atom, weak_id)) = handle else {
        return bad_handle(env);
    };
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let retired = match registry.destroy_session(handle_ref, name_atom, weak_id) {
        DestroyOutcome::Destroyed(retired) => retired,
        DestroyOutcome::AlreadyDestroyed => return Ok(RawWord::atom(ATOM_FALSE)),
        DestroyOutcome::NotASession => {
            drop(registry);
            return bad_handle(env);
        }
    };
    kctx.dir.monitor_flags.publish(&registry);
    drop(registry);
    // The retired session's detached terms are dropped outside the lock.
    drop(retired);
    clear_session_on_all_processes(env, kctx, weak_id);
    if let Some(cs) = env.code_server {
        cs.clear_session_breakpoints(weak_id);
    }
    hand_to_cleaner(kctx, atoms, weak_id);
    Ok(RawWord::atom(ATOM_TRUE))
}

/// The `erts_trace_cleaner` process, once boot has started it.
fn trace_cleaner(kctx: &KernelTurnCtx<'_>) -> Option<RawWord> {
    let word = kctx
        .dir
        .trace_cleaner
        .load(std::sync::atomic::Ordering::Acquire);
    (word != 0).then_some(RawWord(word))
}

/// Queues a destroyed session for the cleaner's next round and wakes it with
/// `notify` (`smp_bp_finisher` and `send_trace_cleaner_notification`). The
/// session's entries are already cleared and inert, as a destroyed OTP
/// session's are; the round releases what remains. Without a cleaner (a VM
/// that did not boot one) the session is released at once.
fn hand_to_cleaner(kctx: &KernelTurnCtx<'_>, atoms: &AtomTable, weak_id: i64) {
    let cleaner = trace_cleaner(kctx);
    let mut registry = kctx
        .dir
        .trace_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(cleaner) = cleaner else {
        registry.forget_tracees(weak_id);
        return;
    };
    registry.cleaner_wait.insert(0, weak_id);
    drop(registry);
    let _ = kctx.dir.send_signal(
        cleaner,
        dreamvm_core_actor::kernel::SignalEnvelope::Message {
            from: RawWord::atom(atoms.intern("system")),
            payload: DetachedTerm::immediate(RawWord::atom(atoms.intern("notify"))),
        },
    );
}

/// `erts_trace_cleaner:check/0` and `send_trace_clean_signal/1`
/// (erl_bif_trace.c), which the preloaded `erts_trace_cleaner` process calls.
pub fn try_eval_cleaner(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let atoms = env.atoms?;
    Some(match (fname, arity) {
        ("check", 0) => {
            // Release the finished round's sessions, then start the next.
            let more = kctx
                .dir
                .trace_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next_cleaner_round();
            Ok(RawWord::atom(if more { ATOM_TRUE } else { ATOM_FALSE }))
        }
        ("send_trace_clean_signal", 1) => send_trace_clean_signal(env, kctx, pc, reds, atoms),
        _ => return None,
    })
}

fn send_trace_clean_signal(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> BifResult {
    let to = env.regs[0];
    let raise = |env: &mut InterpTurnEnv<'_, '_>, reason: u32| {
        Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(reason),
            atoms.intern("erts_trace_cleaner"),
            atoms.intern("send_trace_clean_signal"),
            &[to],
            None,
        ))
    };
    if trace_cleaner(kctx) != Some(env.self_pid) {
        return raise(env, atoms.intern("notsup"));
    }
    if to.as_pid().is_some() {
        // The ack comes back as a message once the process has handled it.
        let round = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cleaner_round;
        let sent = kctx.dir.send_signal(
            to,
            dreamvm_core_actor::kernel::SignalEnvelope::TraceClean {
                cleaner: env.self_pid,
                round,
            },
        );
        return Ok(RawWord::atom(if sent { ATOM_TRUE } else { ATOM_FALSE }));
    }
    if to.as_port().is_some() {
        // A port is cleaned at once (`delete_unalive_trace_refs`); no ack follows.
        let sessions = kctx
            .dir
            .trace_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cleaner_do
            .clone();
        if let Some(subs) = kctx.dir.subsystems() {
            for session in sessions {
                subs.clear_port_session_tracing(session);
            }
        }
        return Ok(RawWord::atom(ATOM_FALSE));
    }
    raise(env, ATOM_BADARG)
}

/// `trace_session_destroy` clears the session's settings on every process and port.
fn clear_session_on_all_processes(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    weak_id: i64,
) {
    let all = dreamvm_core_actor::actor_trace_flags::TF_SESSION_MASK;
    for pid in kctx.dir.all_live_pids() {
        if pid == env.self_pid {
            let cold = crate::beam_ops::ensure_cold_state(env.cold_suspended);
            dreamvm_core_actor::apply_trace_flags(
                kctx.gates,
                cold,
                Some(weak_id),
                false,
                all,
                None,
                pid,
            );
        } else {
            kctx.events.push(crate::cluster::KernelTurnEvent::SetTrace {
                target: pid,
                session: Some(weak_id),
                how: false,
                mask: all,
                explicit_tracer: None,
                acknowledge: false,
            });
        }
    }
    if let Some(subs) = kctx.dir.subsystems() {
        subs.clear_port_session_tracing(weak_id);
    }
}

#[cfg(test)]
mod wide_metric_tests {
    use super::*;
    use dreamvm_core_actor::{LocalTimerWheel, MailboxQueue, XRegFile};
    use dreamvm_core_code::{CodeModule, NUM_F_REGS};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_word::SMALL_MAX;

    fn read_word_u64(heap: &RegionOwner, w: RawWord) -> u64 {
        if let Some(s) = w.as_small() {
            return u64::try_from(s).expect("non-negative small integer");
        }
        heap.with_turn_read(w, |read, bw| {
            let (is_neg, limbs) = dreamvm_core_heap::bigint::read_bigint_limbs(read, bw)?;
            assert!(!is_neg, "wide metric must be a positive bigint");
            assert_eq!(limbs.len(), 1);
            Some(limbs[0])
        })
        .flatten()
        .expect("expected positive integer")
    }

    #[test]
    fn monitor_spec_term_and_reports_preserve_wide_u64_values() {
        let atoms = AtomTable::with_bootstrap();
        let above_small = (SMALL_MAX as u64) + 99;
        let above_i64_max = (i64::MAX as u64) + 55;
        let receiver = RawWord::local_pid(0, 0, 2);
        let subject = RawWord::local_pid(0, 0, 1);

        // 1. `monitor_spec_term` on a process heap.
        let mut heap = RegionOwner::with_capacity(64, 0);
        let module = CodeModule::new(1, &[], vec![], &[], 0);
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
        let mut active_mod_id = 0u32;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];

        let mut env = InterpTurnEnv {
            self_pid: subject,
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
        let spec = SystemMonitorSpec {
            receiver: Some(receiver),
            long_gc: above_small,
            long_schedule: above_i64_max,
            large_heap: u64::MAX,
            long_message_queue: Some((above_small, above_i64_max)),
            busy_port: false,
            busy_dist_port: false,
            msgq_registration: 0,
        };
        let term = monitor_term(&mut env, &atoms, &spec);
        let opts_list = env
            .heap
            .with_turn_read(term, |r, bw| Some(r.tuple_element_1based(bw, 2)?.raw()))
            .flatten()
            .expect("monitor_spec_term tuple");
        let items = crate::beam_ops::unpack_proper_list(env.heap, opts_list).expect("opts list");
        let mut seen = std::collections::HashMap::new();
        for item in items {
            let [k, v] = env
                .heap
                .with_turn_read(item, |r, bw| {
                    Some([
                        r.tuple_element_1based(bw, 1)?.raw(),
                        r.tuple_element_1based(bw, 2)?.raw(),
                    ])
                })
                .flatten()
                .expect("pair");
            let name = atoms.resolve(k.as_atom().unwrap()).unwrap();
            seen.insert(name, v);
        }
        assert_eq!(read_word_u64(env.heap, seen["long_gc"]), above_small);
        assert_eq!(
            read_word_u64(env.heap, seen["long_schedule"]),
            above_i64_max
        );
        assert_eq!(read_word_u64(env.heap, seen["large_heap"]), u64::MAX);
        let [off_w, on_w] = env
            .heap
            .with_turn_read(seen["long_message_queue"], |r, bw| {
                Some([
                    r.tuple_element_1based(bw, 1)?.raw(),
                    r.tuple_element_1based(bw, 2)?.raw(),
                ])
            })
            .flatten()
            .expect("long_message_queue pair");
        assert_eq!(read_word_u64(env.heap, off_w), above_small);
        assert_eq!(read_word_u64(env.heap, on_w), above_i64_max);

        // 2. `report_gc_event` and `report_long_schedule` on `Scratch` heap.
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, recv_pid, _) = dir.reserve_pid_local_or_round_robin(0);
        {
            let mut reg = dir.trace_registry.lock().unwrap();
            reg.legacy_monitor = SystemMonitorSpec {
                receiver: Some(recv_pid),
                long_gc: 1,
                long_schedule: 1,
                large_heap: 1,
                ..SystemMonitorSpec::default()
            };
        }
        report_gc_event(
            &dir,
            &atoms,
            &GcEvent {
                pid: subject,
                long_gc: Some(above_i64_max),
                large_heap: None,
                sizes: [above_small, above_i64_max, 0, 1, 2, u64::MAX],
            },
        );
        report_long_schedule(&dir, &atoms, subject, u64::MAX, [None, None]);

        let slot = dir.slot_for_pid(recv_pid).expect("receiver slot");
        let mut inbox = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        slot.drain_into(&mut inbox);
        assert_eq!(inbox.len(), 2);

        let mut decode_heap = RegionOwner::with_capacity(256, 0);
        // Check `long_gc` payload values.
        let SignalEnvelope::Message { payload: gc_pl, .. } = &inbox[0] else {
            panic!("expected long_gc message");
        };
        let gc_w = gc_pl.materialize_into(&mut decode_heap);
        let gc_info = decode_heap
            .with_turn_read(gc_w, |r, bw| Some(r.tuple_element_1based(bw, 4)?.raw()))
            .flatten()
            .expect("gc info list");
        let gc_pairs = crate::beam_ops::unpack_proper_list(&decode_heap, gc_info).unwrap();
        let mut gc_map = std::collections::HashMap::new();
        for p in gc_pairs {
            let [k, v] = decode_heap
                .with_turn_read(p, |r, bw| {
                    Some([
                        r.tuple_element_1based(bw, 1)?.raw(),
                        r.tuple_element_1based(bw, 2)?.raw(),
                    ])
                })
                .flatten()
                .unwrap();
            gc_map.insert(
                atoms.resolve(k.as_atom().unwrap()).unwrap(),
                read_word_u64(&decode_heap, v),
            );
        }
        assert_eq!(gc_map["timeout"], above_i64_max);
        assert_eq!(gc_map["old_heap_block_size"], above_small);
        assert_eq!(gc_map["heap_block_size"], above_i64_max);
        assert_eq!(gc_map["heap_size"], u64::MAX);

        // Check `long_schedule` timeout value.
        let SignalEnvelope::Message { payload: ls_pl, .. } = &inbox[1] else {
            panic!("expected long_schedule message");
        };
        let ls_w = ls_pl.materialize_into(&mut decode_heap);
        let ls_info = decode_heap
            .with_turn_read(ls_w, |r, bw| Some(r.tuple_element_1based(bw, 4)?.raw()))
            .flatten()
            .expect("long_schedule info");
        let ls_pairs = crate::beam_ops::unpack_proper_list(&decode_heap, ls_info).unwrap();
        let timeout_v = decode_heap
            .with_turn_read(ls_pairs[0], |r, bw| {
                Some(r.tuple_element_1based(bw, 2)?.raw())
            })
            .flatten()
            .unwrap();
        assert_eq!(read_word_u64(&decode_heap, timeout_v), u64::MAX);
    }

    /// A legacy `long_message_queue` monitor for `receiver`, installed as
    /// `erlang:system_monitor/2` does.
    fn monitor_queue_for(dir: &PidSlotDirectory, receiver: RawWord) {
        let mut registry = dir.trace_registry.lock().unwrap();
        let mut spec = SystemMonitorSpec {
            receiver: Some(receiver),
            long_message_queue: Some((0, 2)),
            ..SystemMonitorSpec::default()
        };
        spec.rebind_msgq(&registry.legacy_monitor);
        registry.legacy_monitor = spec;
        dir.monitor_flags.publish(&registry);
    }

    fn queued_events(dir: &PidSlotDirectory, receiver: RawWord) -> usize {
        let slot = dir.slot_for_pid(receiver).expect("receiver slot");
        let mut inbox = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        slot.drain_into(&mut inbox);
        inbox.len()
    }

    #[test]
    fn a_queued_crossing_never_reaches_a_replacement_receiver() {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, subject, _) = dir.reserve_pid_local_or_round_robin(0);
        let (_, first, _) = dir.reserve_pid_local_or_round_robin(0);
        let (_, second, _) = dir.reserve_pid_local_or_round_robin(0);

        // A drained crossing is reported after the receiver was replaced.
        monitor_queue_for(&dir, first);
        let mut mailbox = MailboxQueue::new();
        watch_message_queue(&dir, &mut mailbox);
        mailbox.push_back(RawWord::small(1));
        mailbox.push_back(RawWord::small(2));
        let drained = mailbox.take_msgq_crossings();
        assert_eq!(drained.len(), 1);
        monitor_queue_for(&dir, second);
        report_msgq_crossings(&dir, &atoms, subject, drained);
        assert_eq!(queued_events(&dir, first), 0);
        assert_eq!(queued_events(&dir, second), 0);

        // A crossing still pending in the mailbox when the receiver is replaced
        // again is retired when the process rereads the monitors.
        watch_message_queue(&dir, &mut mailbox);
        mailbox.push_back(RawWord::small(3));
        monitor_queue_for(&dir, first);
        watch_message_queue(&dir, &mut mailbox);
        report_msgq_crossings(&dir, &atoms, subject, mailbox.take_msgq_crossings());
        assert_eq!(queued_events(&dir, first), 0);
        assert_eq!(queued_events(&dir, second), 0);

        // The replacement is told of the crossings it sees itself.
        mailbox.push_back(RawWord::small(4));
        report_msgq_crossings(&dir, &atoms, subject, mailbox.take_msgq_crossings());
        assert_eq!(queued_events(&dir, first), 1);
    }

    /// The same through `erlang:system_monitor/2` as a process calls it: a
    /// crossing the watching process queued for the old receiver does not reach
    /// the receiver that replaced it.
    #[test]
    fn replacing_the_monitor_receiver_retires_the_crossings_queued_for_the_old_one() {
        let atoms = AtomTable::with_bootstrap();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, subject, _) = dir.reserve_pid_local_or_round_robin(0);
        let (_, first, _) = dir.reserve_pid_local_or_round_robin(0);
        let (_, second, _) = dir.reserve_pid_local_or_round_robin(0);

        let mut heap = RegionOwner::with_capacity(128, 0);
        let module = CodeModule::new(1, &[], vec![], &[], 0);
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
        let mut active_mod_id = 0u32;
        let mut young_stack_watermark = 0usize;
        let mut gc_reductions = 0u32;
        let mut ic_table = [];
        let mut gates = 0u32;
        let mut trap_exit = false;
        let mut links = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        let mut events = Vec::new();
        let mut env = InterpTurnEnv {
            self_pid: subject,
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
            default_young_cap: 128,
            default_old_cap: 0,
            total_reds_base: 0,
            turn_budget: 4000,
            answering_for_rust_home: false,
        };

        let limits = alloc_tuple_gc(&mut env, &[RawWord::small(0), RawWord::small(2)]);
        let option = alloc_tuple_gc(
            &mut env,
            &[RawWord::atom(atoms.intern("long_message_queue")), limits],
        );
        let options = alloc_cons_gc(&mut env, option, RawWord::nil());
        let legacy = RawWord::atom(atoms.intern("legacy"));
        let mut set_receiver = |env: &mut InterpTurnEnv<'_, '_>, receiver: RawWord| {
            env.regs[0] = legacy;
            env.regs[1] = receiver;
            env.regs[2] = options;
            system_monitor_set(env, &mut kctx, 0, 4000, &atoms).expect("system_monitor/2");
        };

        // Two messages cross the limit while `first` is the receiver.
        set_receiver(&mut env, first);
        watch_message_queue(&dir, env.mailbox);
        env.mailbox.push_back(RawWord::small(1));
        env.mailbox.push_back(RawWord::small(2));
        let crossings = env.mailbox.take_msgq_crossings();
        assert_eq!(crossings.len(), 1);

        // The call that replaces the receiver comes before the crossing is
        // reported, and the crossing is the old receiver's.
        set_receiver(&mut env, second);
        report_msgq_crossings(&dir, &atoms, subject, crossings);
        assert_eq!(queued_events(&dir, first), 0);
        assert_eq!(queued_events(&dir, second), 0);
    }
}

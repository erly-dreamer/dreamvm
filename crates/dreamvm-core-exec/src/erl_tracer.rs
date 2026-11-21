//! `erl_tracer`'s NIFs, the default tracer module OTP loads at boot
//! (`erl_init:start/2` calls `erl_tracer:on_load/0`). Both follow
//! `erts/emulator/nifs/common/erl_tracer_nif.c`.

use dreamvm_core_actor::{DetachedTerm, PidSlotDirectory};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
use dreamvm_core_word::RawWord;

use crate::beam_ops::alloc_tuple_gc;
use crate::cluster::{KernelTurnCtx, emit_beam_send_with_opts};
use crate::interp::InterpTurnEnv;

/// `erl_tracer:enabled/3` and `erl_tracer:trace/5`, or `None` for any other function.
pub(crate) fn try_eval_erl_tracer_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    fname: &str,
    arity: u8,
) -> Option<RawWord> {
    match (fname, arity) {
        ("enabled", 3) => Some(enabled(env, kctx.dir)),
        ("trace", 5) => Some(trace(env, kctx)),
        _ => None,
    }
}

/// `trace` while the tracer (a local pid or port) lives and is not the tracee; otherwise
/// `remove` for `trace_status`, so the trace point goes, and `discard` for anything else.
fn enabled(env: &mut InterpTurnEnv<'_, '_>, dir: &PidSlotDirectory) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::nil();
    };
    let [tag, tracer, tracee] = [env.regs[0], env.regs[1], env.regs[2]];
    let discard = RawWord::atom(atoms.intern("discard"));
    let dead = if tag == RawWord::atom(atoms.intern("trace_status")) {
        RawWord::atom(atoms.intern("remove"))
    } else {
        discard
    };
    let local = tracer.as_pid().is_some() || tracer.as_port().is_some();
    if !local || !dir.is_alive_or_open(tracer) {
        dead
    } else if tracer == tracee {
        discard
    } else {
        RawWord::atom(atoms.intern("trace"))
    }
}

/// Builds `{trace, Tracee, Tag, Msg}` (or `{seq_trace, Label, Msg}`, or `{trace, Tracee, Tag,
/// Msg, Extra}` when `Opts` has `extra`), appends `match_spec_result`, `scheduler_id` and a
/// `timestamp` (making the tag `trace_ts`) from `Opts`, and sends it to the tracer process or,
/// as external term format, to the tracer port. Always answers `ok`.
fn trace(env: &mut InterpTurnEnv<'_, '_>, kctx: &mut KernelTurnCtx<'_>) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::nil();
    };
    let ok = RawWord::atom(dreamvm_core_word::ATOM_OK);
    let tracer = env.regs[1];
    if tracer.as_pid().is_none() && tracer.as_port().is_none() {
        return ok;
    }
    let a = |name: &str| RawWord::atom(atoms.intern(name));
    let timestamp = opt(env, a("timestamp"));
    let ts = match timestamp {
        None => None,
        Some(kind) if kind == a("monotonic") => Some(RawWord::small(monotonic_ns())),
        Some(kind) if kind == a("strict_monotonic") => {
            let unique = dreamvm_core_heap::clock::next_monotonic_unique() - (1_i64 << 46);
            Some(alloc_tuple_gc(
                env,
                &[RawWord::small(monotonic_ns()), RawWord::small(unique)],
            ))
        }
        Some(kind) if kind == a("timestamp") => {
            let us = dreamvm_core_heap::clock::erlang_now_us();
            Some(triple(env, us))
        }
        Some(kind) if kind == a("cpu_timestamp") => Some(match thread_cpu_us() {
            Some(us) => triple(env, us),
            None => RawWord::atom(dreamvm_core_word::ATOM_BADARG),
        }),
        // An unknown timestamp kind sends nothing (`erl_tracer_nif.c`, `goto error`).
        Some(_) => return ok,
    };
    if let Some(ts) = ts {
        env.saved_words.push(ts);
    }
    // Re-read the arguments and options: building the timestamp may have collected.
    let [tag, label_or_tracee, msg] = [env.regs[0], env.regs[2], env.regs[3]];
    let mut words: Vec<RawWord> = Vec::with_capacity(8);
    if let Some(extra) = opt(env, a("extra")) {
        words.extend([a("trace"), label_or_tracee, tag, msg, extra]);
    } else if tag == a("seq_trace") {
        words.extend([a("seq_trace"), label_or_tracee, msg]);
    } else {
        words.extend([a("trace"), label_or_tracee, tag, msg]);
    }
    words.extend(opt(env, a("match_spec_result")));
    words.extend(opt(env, a("scheduler_id")));
    if ts.is_some() {
        words.push(env.saved_words.pop().unwrap_or(RawWord::nil()));
        if words[0] == a("trace") {
            words[0] = a("trace_ts");
        }
    }
    let msg = alloc_tuple_gc(env, &words);
    if tracer.as_port().is_some() {
        send_to_port(env, kctx, tracer, msg);
    } else {
        let _ = emit_beam_send_with_opts(env, Some(kctx), tracer, msg, false, false, false);
    }
    ok
}

/// `Opts` (argument 5) value for `key`, if `Opts` is a map that has it.
fn opt(env: &mut InterpTurnEnv<'_, '_>, key: RawWord) -> Option<RawWord> {
    let opts = env.regs[4];
    env.heap
        .with_heap_mut(|h| flatmap_or_hamt_get_in_heap(h, opts, key))
        .and_then(|(found, _)| found.ok())
}

fn monotonic_ns() -> i64 {
    dreamvm_core_heap::clock::core_monotonic_epoch()
        .elapsed()
        .as_nanos() as i64
}

/// `{MegaSecs, Secs, MicroSecs}` for `us` microseconds.
fn triple(env: &mut InterpTurnEnv<'_, '_>, us: i64) -> RawWord {
    alloc_tuple_gc(
        env,
        &[
            RawWord::small(us / 1_000_000_000_000),
            RawWord::small(us / 1_000_000 % 1_000_000),
            RawWord::small(us % 1_000_000),
        ],
    )
}

/// The calling thread's CPU time, as ERTS's `enif_cpu_time` reads `CLOCK_THREAD_CPUTIME_ID`.
#[cfg(unix)]
fn thread_cpu_us() -> Option<i64> {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Some(t.tv_sec * 1_000_000 + t.tv_nsec / 1_000)
}

#[cfg(not(unix))]
fn thread_cpu_us() -> Option<i64> {
    None
}

/// A port tracer receives the message as an external-term-format binary command.
fn send_to_port(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    port: RawWord,
    msg: RawWord,
) {
    let (Some(subs), Some(atoms), Some(cs)) = (kctx.dir.subsystems(), env.atoms, env.code_server)
    else {
        return;
    };
    let payload = DetachedTerm::from_owner(env.heap, msg);
    let mut scratch = RegionOwner::with_capacity(16, 4);
    let root = payload.materialize_into(&mut scratch);
    let identity = cs
        .local_vm_id
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let encoded = scratch.with_turn_read(root, |read, bw| {
        dreamvm_core_heap::etf_wire::encode_etf_v131(
            read,
            bw.raw(),
            atoms,
            &cs.nodes,
            &identity,
            dreamvm_core_heap::etf_wire::EtfEncodeOpts::default(),
        )
    });
    if let Some(Ok(bytes)) = encoded {
        // A tracer port's own trace events would trace the tracing itself.
        let _ = subs.port_command(port, env.self_pid, Some(&bytes), 0, &mut Vec::new());
    }
}

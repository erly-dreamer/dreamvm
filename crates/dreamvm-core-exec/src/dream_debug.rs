//! Native `dreamvm_debug` BIFs (`ShadowRing` arming & inspection, per-actor CoW
//! line breakpoints on standard `.beam` bytecode, and `process` / `tree` / dev `node`
//! scoped freezes with mandatory `120s` auto-thaw leases).

use dreamvm_core_actor::{
    DEFAULT_FREEZE_LEASE_MS, DebugControlOp, DebugGuardrailEvent, DetachedTerm, FreezeScope,
    SHADOW_HEAD_CAP, SHADOW_TAIL_CAP, ShadowRing, SignalEnvelope, SuspendSignal, TurnOutcome,
    gate_bits,
};
use dreamvm_core_word::{ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, RawWord, TAG_TUPLE};

use crate::beam_ops::{
    alloc_cons_gc, alloc_flatmap_gc, alloc_tuple_gc, alloc_utf8_charlist_gc, eval_type_test,
    raise_bif_error_with_frame,
};
use crate::cluster::{KernelTurnCtx, KernelTurnEvent};
use crate::interp::InterpTurnEnv;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// Synthetic suspender PID word representing `FreezeLease` `lease_id` inside
/// `ColdSuspendedState.suspended_by` (`sched_id == 0xFFFE`, disjoint from all real shards).
#[inline]
#[must_use]
pub fn lease_suspender_word(lease_id: u64) -> RawWord {
    RawWord::local_pid(0xFFFE, 1, (lease_id & 0xFFFF_FFFF) as u32)
}

/// Evaluates `dreamvm_debug:*` BIFs inside the scheduler kernel.
pub fn try_eval_dreamvm_debug_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let known = matches!(
        (fname, arity),
        ("shadow_stack", 1 | 2)
            | ("arm_break", 2)
            | ("breakpoint", 3)
            | ("breakpoints", 1)
            | ("freeze", 2 | 3)
            | ("thaw", 1)
            | ("guardrails", 0)
    );
    if !known {
        return None;
    }
    Some(match (fname, arity) {
        ("shadow_stack", 1) => shadow_stack_get(env, kctx, pc, reds),
        ("shadow_stack", 2) => shadow_stack_set(env, kctx, pc, reds),
        ("arm_break", 2) => arm_break(env, kctx, pc, reds),
        ("breakpoint", 3) => set_cow_breakpoint(env, pc, reds),
        ("breakpoints", 1) => get_cow_breakpoints(env, pc, reds),
        ("freeze", 2) => freeze_scope(env, kctx, pc, reds, DEFAULT_FREEZE_LEASE_MS),
        ("freeze", 3) => {
            let Some(ms) = env.regs[2].as_small().filter(|&m| m > 0) else {
                return Some(badarg(env, pc, reds, fname, arity));
            };
            freeze_scope(env, kctx, pc, reds, ms as u64)
        }
        ("thaw", 1) => thaw_lease(env, kctx, pc, reds),
        ("guardrails", 0) => list_guardrails(env, kctx),
        _ => unreachable!(),
    })
}

fn badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> BifResult {
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let m = atoms.intern("dreamvm_debug");
    let f = atoms.intern(fname);
    let r = atoms.intern("badarg");
    let args: Vec<RawWord> = env.regs[..usize::from(arity)].to_vec();
    Err(raise_bif_error_with_frame(
        env,
        pc,
        reds,
        RawWord::atom(r),
        m,
        f,
        &args,
        None,
    ))
}

fn resolve_target_pid(kctx: &KernelTurnCtx<'_>, spec: RawWord) -> Result<Option<RawWord>, ()> {
    if spec.as_pid().is_some() {
        return Ok(kctx.dir.is_alive(spec).then_some(spec));
    }
    if let Some(name_atom) = spec.as_atom() {
        return Ok(kctx
            .dir
            .whereis_name(name_atom)
            .filter(|&p| p.as_pid().is_some()));
    }
    Err(())
}

/// Builds `{ok, #{armed => Bool, frames => [...], dropped => Int}}` on `env.heap` for `env`'s actor.
pub(crate) fn build_shadow_stack_map(env: &mut InterpTurnEnv<'_, '_>, armed_gate: bool) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::nil();
    };
    let ring_data = env
        .cold_suspended
        .as_deref()
        .and_then(|c| c.shadow_ring.as_deref())
        .map(ShadowRing::ordered_frames);
    let armed = armed_gate || ring_data.is_some();
    let (head, dropped, tail) = ring_data.unwrap_or_else(|| (Vec::new(), 0, Vec::new()));

    // Render newest-first (`tail.rev()` -> `{dreamvm_elided_gap, dropped}` -> `head.rev()`).
    let mut items: Vec<RawWord> = Vec::new();
    let base = env.saved_words.len();

    let mut ordered_newest_first = Vec::with_capacity(head.len() + tail.len() + 1);
    for sf in tail.into_iter().rev() {
        ordered_newest_first.push(Ok(sf));
    }
    if dropped > 0 {
        ordered_newest_first.push(Err(dropped));
    }
    for sf in head.into_iter().rev() {
        ordered_newest_first.push(Ok(sf));
    }

    for entry in ordered_newest_first {
        let term = match entry {
            Err(gap) => {
                let tag = RawWord::atom(atoms.intern("dreamvm_elided_gap"));
                alloc_tuple_gc(env, &[tag, RawWord::small(gap as i64)])
            }
            Ok(sf) => {
                let loc = resolve_shadow_frame_loc(env, sf);
                let mut info = RawWord::nil();
                if sf.repeat > 1 {
                    let rep_tup = alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(atoms.intern("repeats")),
                            RawWord::small(i64::from(sf.repeat)),
                        ],
                    );
                    info = alloc_cons_gc(env, rep_tup, info);
                }
                env.saved_words.push(info);
                let elided_tup = alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(atoms.intern("elided")),
                        RawWord::atom(ATOM_TRUE),
                    ],
                );
                let info = env.saved_words.pop().unwrap_or(RawWord::nil());
                let mut info = alloc_cons_gc(env, elided_tup, info);
                if let Some((file_str, line_num)) = loc {
                    if line_num > 0 {
                        env.saved_words.push(info);
                        let line_tup = alloc_tuple_gc(
                            env,
                            &[
                                RawWord::atom(atoms.intern("line")),
                                RawWord::small(i64::from(line_num)),
                            ],
                        );
                        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                        info = alloc_cons_gc(env, line_tup, prev);
                    }
                    env.saved_words.push(info);
                    let fchars = alloc_utf8_charlist_gc(env, &file_str);
                    env.saved_words.push(fchars);
                    let fc = env.saved_words.pop().unwrap_or(RawWord::nil());
                    let file_tup = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("file")), fc]);
                    let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                    info = alloc_cons_gc(env, file_tup, prev);
                }
                alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(sf.module_atom),
                        RawWord::atom(sf.fun_atom),
                        RawWord::small(i64::from(sf.arity)),
                        info,
                    ],
                )
            }
        };
        env.saved_words.push(term);
        items.push(term);
    }

    let count = items.len();
    let mut frames_list = RawWord::nil();
    for idx in (0..count).rev() {
        env.saved_words.push(frames_list);
        let elem = env.saved_words[base + idx];
        let tail_w = env.saved_words.pop().unwrap_or(RawWord::nil());
        frames_list = alloc_cons_gc(env, elem, tail_w);
    }
    env.saved_words.truncate(base);

    alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("armed")),
                RawWord::atom(if armed { ATOM_TRUE } else { ATOM_FALSE }),
            ),
            (
                RawWord::atom(atoms.intern("dropped")),
                RawWord::small(dropped as i64),
            ),
            (RawWord::atom(atoms.intern("frames")), frames_list),
        ],
    )
}

pub(crate) fn resolve_shadow_frame_loc(
    env: &InterpTurnEnv<'_, '_>,
    sf: dreamvm_core_actor::ShadowFrame,
) -> Option<(String, u32)> {
    let cs = env.code_server?;
    let module = cs
        .get_by_id(u32::from(sf.mod_id_low16))
        .filter(|m| m.name_atom == sf.module_atom)
        .or_else(|| cs.get_active(sf.module_atom).map(|a| &**a))?;
    let f = module.function_containing_pc(sf.insn_pc)?;
    crate::beam_ops::frame_location(env.atoms, module, sf.insn_pc, f.func_info_pc)
}

fn shadow_stack_get(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> BifResult {
    let spec = env.regs[0];
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let noproc = RawWord::atom(atoms.intern("noproc"));

    if let Some(reply) = env
        .cold_suspended
        .as_mut()
        .and_then(|c| c.process_info_reply.take())
    {
        let reply = reply.materialize_into(env.heap);
        return Ok(match crate::cluster::tuple2_elements(env.heap, reply) {
            Some([_, answer]) => alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), answer]),
            None => noproc,
        });
    }

    let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
        return badarg(env, pc, reds, "shadow_stack", 1);
    };
    let Some(target) = target_opt else {
        return Ok(noproc);
    };
    if target == env.self_pid {
        let armed = (*kctx.gates & gate_bits::SHADOW_STACK) != 0;
        let map = build_shadow_stack_map(env, armed);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), map]));
    }
    Err(crate::cluster::park_on_target_answer(
        env,
        kctx,
        pc,
        reds,
        target,
        DetachedTerm::immediate(RawWord::nil()),
        crate::cluster::SHADOW_STACK_INSPECT_ASK,
    ))
}

fn shadow_stack_set(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> BifResult {
    let (spec, opts_w) = (env.regs[0], env.regs[1]);
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let noproc = RawWord::atom(atoms.intern("noproc"));
    let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
        return badarg(env, pc, reds, "shadow_stack", 2);
    };
    let op = if opts_w == RawWord::atom(ATOM_TRUE) {
        DebugControlOp::ArmShadow {
            head_cap: SHADOW_HEAD_CAP,
            tail_cap: SHADOW_TAIL_CAP,
            backtrace_depth: Some(32),
            include_in_beam_stacktrace: true,
        }
    } else if opts_w == RawWord::atom(ATOM_FALSE) {
        DebugControlOp::DisarmShadow
    } else if eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Map, opts_w) {
        let head_key = RawWord::atom(atoms.intern("head"));
        let tail_key = RawWord::atom(atoms.intern("tail"));
        let parsed = env
            .heap
            .with_turn_read(opts_w, |read, _| {
                let h = match dreamvm_core_heap::term_cmp::map_get_general(
                    read, opts_w, head_key, None,
                )
                .ok()
                .flatten()
                {
                    Some(w) => w.as_small().filter(|&n| (1..=256).contains(&n))? as usize,
                    None => SHADOW_HEAD_CAP,
                };
                let t = match dreamvm_core_heap::term_cmp::map_get_general(
                    read, opts_w, tail_key, None,
                )
                .ok()
                .flatten()
                {
                    Some(w) => w.as_small().filter(|&n| (2..=512).contains(&n))? as usize,
                    None => SHADOW_TAIL_CAP,
                };
                Some((h, t))
            })
            .flatten();
        let Some((h, t)) = parsed else {
            return badarg(env, pc, reds, "shadow_stack", 2);
        };
        DebugControlOp::ArmShadow {
            head_cap: h,
            tail_cap: t,
            backtrace_depth: Some(32),
            include_in_beam_stacktrace: true,
        }
    } else {
        return badarg(env, pc, reds, "shadow_stack", 2);
    };

    let Some(target) = target_opt else {
        return Ok(noproc);
    };
    if target == env.self_pid {
        let cold = env
            .cold_suspended
            .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
        match op {
            DebugControlOp::ArmShadow {
                head_cap,
                tail_cap,
                backtrace_depth,
                include_in_beam_stacktrace,
            } => {
                *kctx.gates |= gate_bits::SHADOW_STACK | gate_bits::JIT_EXCLUDE;
                cold.shadow_ring = Some(Box::new(ShadowRing::with_capacities_and_beam_trace(
                    head_cap,
                    tail_cap,
                    include_in_beam_stacktrace,
                )));
                cold.shadow_backtrace_depth = backtrace_depth;
            }
            DebugControlOp::DisarmShadow => {
                *kctx.gates &= !gate_bits::SHADOW_STACK;
                if (*kctx.gates & gate_bits::INTERP_REQUIRED_MASK) == 0 {
                    *kctx.gates &= !gate_bits::JIT_EXCLUDE;
                }
                cold.shadow_ring = None;
                cold.shadow_backtrace_depth = None;
            }
            DebugControlOp::ArmBreak { .. } => unreachable!(),
        }
        return Ok(RawWord::atom(ATOM_OK));
    }
    if !kctx.dir.is_alive(target) {
        return Ok(noproc);
    }
    kctx.events.push(KernelTurnEvent::TargetRequest {
        target,
        signal: SignalEnvelope::DebugControl(op),
        dead_reply: None,
    });
    Ok(RawWord::atom(ATOM_OK))
}

fn arm_break(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> BifResult {
    let (spec, enable_w) = (env.regs[0], env.regs[1]);
    let on = if enable_w == RawWord::atom(ATOM_TRUE) {
        true
    } else if enable_w == RawWord::atom(ATOM_FALSE) {
        false
    } else {
        return badarg(env, pc, reds, "arm_break", 2);
    };
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let noproc = RawWord::atom(atoms.intern("noproc"));
    let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
        return badarg(env, pc, reds, "arm_break", 2);
    };
    let Some(target) = target_opt else {
        return Ok(noproc);
    };
    if target == env.self_pid {
        let cold = env
            .cold_suspended
            .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
        if on {
            *kctx.gates |= gate_bits::DEBUG_BREAK | gate_bits::JIT_EXCLUDE;
        } else {
            *kctx.gates &= !gate_bits::DEBUG_BREAK;
            if (*kctx.gates & gate_bits::INTERP_REQUIRED_MASK) == 0 {
                *kctx.gates &= !gate_bits::JIT_EXCLUDE;
            }
            cold.cow_step_skip = None;
        }
        return Ok(RawWord::atom(ATOM_OK));
    }
    if !kctx.dir.is_alive(target) {
        return Ok(noproc);
    }
    kctx.events.push(KernelTurnEvent::TargetRequest {
        target,
        signal: SignalEnvelope::DebugControl(DebugControlOp::ArmBreak { on }),
        dead_reply: None,
    });
    Ok(RawWord::atom(ATOM_OK))
}

fn set_cow_breakpoint(env: &mut InterpTurnEnv<'_, '_>, pc: usize, reds: u32) -> BifResult {
    let (mod_w, line_w, enable_w) = (env.regs[0], env.regs[1], env.regs[2]);
    let Some(mod_atom) = mod_w.as_atom() else {
        return badarg(env, pc, reds, "breakpoint", 3);
    };
    let Some(line) = line_w
        .as_small()
        .filter(|&l| (1..=i64::from(u32::MAX)).contains(&l))
    else {
        return badarg(env, pc, reds, "breakpoint", 3);
    };
    let on = if enable_w == RawWord::atom(ATOM_TRUE) {
        true
    } else if enable_w == RawWord::atom(ATOM_FALSE) {
        false
    } else {
        return badarg(env, pc, reds, "breakpoint", 3);
    };
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return badarg(env, pc, reds, "breakpoint", 3);
    };
    match cs.set_cow_line_breakpoint(mod_atom, line as u32, on) {
        Ok(verified) => Ok(alloc_tuple_gc(
            env,
            &[RawWord::atom(ATOM_OK), RawWord::small(i64::from(verified))],
        )),
        Err(reason) => Ok(alloc_tuple_gc(
            env,
            &[
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(atoms.intern(reason)),
            ],
        )),
    }
}

fn get_cow_breakpoints(env: &mut InterpTurnEnv<'_, '_>, pc: usize, reds: u32) -> BifResult {
    let Some(mod_atom) = env.regs[0].as_atom() else {
        return badarg(env, pc, reds, "breakpoints", 1);
    };
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return badarg(env, pc, reds, "breakpoints", 1);
    };
    if cs.get_active(mod_atom).is_none() {
        return Ok(alloc_tuple_gc(
            env,
            &[
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(atoms.intern("not_loaded")),
            ],
        ));
    }
    let lines = cs.cow_breakpoints_of_module(mod_atom);
    let inst = cs.has_cow_instrumented(mod_atom);
    let mut list = RawWord::nil();
    for l in lines.into_iter().rev() {
        list = alloc_cons_gc(env, RawWord::small(i64::from(l)), list);
    }
    let map = alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("instrumented")),
                RawWord::atom(if inst { ATOM_TRUE } else { ATOM_FALSE }),
            ),
            (RawWord::atom(atoms.intern("lines")), list),
        ],
    );
    Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), map]))
}

fn freeze_scope(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    lease_ms: u64,
) -> BifResult {
    let (spec, scope_w) = (env.regs[0], env.regs[1]);
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return badarg(env, pc, reds, "freeze", 2);
    };
    let Some(scope_atom) = scope_w.as_atom() else {
        return badarg(env, pc, reds, "freeze", 2);
    };
    let scope = match atoms.resolve(scope_atom).as_deref() {
        Some("process") => FreezeScope::Process,
        Some("tree") => FreezeScope::Tree,
        Some("node") => FreezeScope::Node,
        _ => return badarg(env, pc, reds, "freeze", 2),
    };
    if scope == FreezeScope::Node && !cs.debugger.enabled() {
        let now_ms = env.timer_wheel.current_ms;
        kctx.dir
            .debug_freezes
            .record_guardrail(DebugGuardrailEvent {
            kind: "node_freeze_refused",
            detail:
                "whole-node freeze requires +D dev mode; use process or tree scope in production"
                    .to_string(),
            remediation_verb: "dreamvm_debug:freeze(Pid, tree)",
            timestamp_ms: now_ms,
        });
        let hint = alloc_utf8_charlist_gc(env, "dreamvm_debug:freeze(Pid, tree)");
        let reason = alloc_tuple_gc(
            env,
            &[RawWord::atom(atoms.intern("dev_mode_required")), hint],
        );
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]));
    }

    let targets: Vec<RawWord> = match scope {
        FreezeScope::Process => {
            let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
                return badarg(env, pc, reds, "freeze", 2);
            };
            let Some(t) = target_opt else {
                return Ok(RawWord::atom(atoms.intern("noproc")));
            };
            if t == env.self_pid {
                return badarg(env, pc, reds, "freeze", 2);
            }
            vec![t]
        }
        FreezeScope::Tree => {
            let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
                return badarg(env, pc, reds, "freeze", 2);
            };
            let Some(root) = target_opt else {
                return Ok(RawWord::atom(atoms.intern("noproc")));
            };
            kctx.dir
                .collect_process_subtree(root)
                .into_iter()
                .filter(|&p| p != env.self_pid)
                .collect()
        }
        FreezeScope::Node => {
            let boot_init = cs.boot_init.get().copied();
            kctx.dir
                .all_live_pids()
                .into_iter()
                .filter(|&p| p != env.self_pid && Some(p) != boot_init)
                .collect()
        }
    };

    let now_ms = env.timer_wheel.current_ms;
    let lease_id = kctx.dir.debug_freezes.register_lease(
        scope,
        env.self_pid,
        targets.clone(),
        now_ms,
        lease_ms,
    );
    let suspender = lease_suspender_word(lease_id);
    for &t in &targets {
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target: t,
            signal: SignalEnvelope::Suspend(SuspendSignal::Monitor { suspender }),
            dead_reply: None,
        });
    }
    let mut pid_list = RawWord::nil();
    for p in targets.into_iter().rev() {
        pid_list = alloc_cons_gc(env, p, pid_list);
    }
    Ok(alloc_tuple_gc(
        env,
        &[
            RawWord::atom(ATOM_OK),
            RawWord::small(lease_id as i64),
            pid_list,
        ],
    ))
}

fn thaw_lease(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> BifResult {
    let Some(lease_id) = env.regs[0].as_small().filter(|&n| n > 0) else {
        return badarg(env, pc, reds, "thaw", 1);
    };
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let Some(lease) = kctx.dir.debug_freezes.thaw_lease(lease_id as u64) else {
        return Ok(alloc_tuple_gc(
            env,
            &[
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(atoms.intern("not_found")),
            ],
        ));
    };
    let suspender = lease_suspender_word(lease.lease_id);
    for target in lease.frozen_pids {
        // Also arm single-step skip if resuming from a CoW breakpoint hit.
        let _ = kctx.dir.send_signal(
            target,
            SignalEnvelope::Suspend(SuspendSignal::Demonitor { suspender }),
        );
    }
    Ok(RawWord::atom(ATOM_OK))
}

fn list_guardrails(env: &mut InterpTurnEnv<'_, '_>, kctx: &KernelTurnCtx<'_>) -> BifResult {
    let Some(atoms) = env.atoms else {
        return Ok(RawWord::nil());
    };
    let events = kctx.dir.debug_freezes.guardrail_events();
    let base = env.saved_words.len();
    for ev in &events {
        let detail_w = alloc_utf8_charlist_gc(env, &ev.detail);
        env.saved_words.push(detail_w);
        let rem_w = alloc_utf8_charlist_gc(env, ev.remediation_verb);
        let det = env.saved_words.pop().unwrap_or(RawWord::nil());
        let map = alloc_flatmap_gc(
            env,
            &[
                (RawWord::atom(atoms.intern("detail")), det),
                (
                    RawWord::atom(atoms.intern("kind")),
                    RawWord::atom(atoms.intern(ev.kind)),
                ),
                (RawWord::atom(atoms.intern("remediation")), rem_w),
                (
                    RawWord::atom(atoms.intern("timestamp_ms")),
                    RawWord::small(ev.timestamp_ms as i64),
                ),
            ],
        );
        env.saved_words.push(map);
    }
    let count = events.len();
    let mut list = RawWord::nil();
    for idx in (0..count).rev() {
        env.saved_words.push(list);
        let m = env.saved_words[base + idx];
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, m, prev);
    }
    env.saved_words.truncate(base);
    Ok(list)
}

#[allow(dead_code)]
fn _is_tuple(w: RawWord) -> bool {
    w.tag() == TAG_TUPLE
}

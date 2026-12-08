//! Native `dreamvm_debug` BIFs (`ShadowRing` arming & inspection, per-actor CoW
//! line breakpoints on standard `.beam` bytecode, and `process` / `tree` / dev `node`
//! scoped freezes with auto-thaw leases of 120 seconds by default. Explicit
//! positive leases are capped at 600 seconds.

use dreamvm_core_actor::{
    DEFAULT_FREEZE_LEASE_MS, DebugControlOp, DebugGuardrailEvent, DetachedTerm, FreezeScope,
    SHADOW_HEAD_CAP, SHADOW_TAIL_CAP, ShadowRing, SignalEnvelope, SuspendSignal, TurnOutcome,
    gate_bits,
};
use dreamvm_core_word::{ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, RawWord, SMALL_MAX};

use crate::beam_ops::{
    alloc_cons_gc, alloc_flatmap_gc, alloc_tuple_gc, alloc_u64_gc, alloc_utf8_charlist_gc,
    eval_type_test, raise_bif_error_with_frame,
};
use crate::cluster::{KernelTurnCtx, KernelTurnEvent};
use crate::interp::InterpTurnEnv;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// Suspender token for `FreezeLease` `lease_id` inside
/// `ColdSuspendedState.suspended_by`. It is a negative small integer, so it is never a
/// pid: a process's own `suspend_process/1` holds are pids, and
/// [`is_lease_suspender`] tells the two apart. Lease ids count up from one, so the
/// 60 bits a small integer keeps for the id distinguish every lease a node can mint.
#[inline]
#[must_use]
pub fn lease_suspender_word(lease_id: u64) -> RawWord {
    RawWord::small(-1 - (lease_id & SMALL_MAX as u64) as i64)
}

/// Whether a lease id fits the small integer that `freeze/2,3` hands out and `thaw/1` takes
/// back, and that [`lease_suspender_word`] keeps whole. A node would have to mint `2^60`
/// leases to pass it.
#[inline]
#[must_use]
pub fn lease_id_fits(lease_id: u64) -> bool {
    lease_id <= SMALL_MAX as u64
}

/// Whether `suspender` is a lease token minted by [`lease_suspender_word`].
#[inline]
#[must_use]
pub fn is_lease_suspender(suspender: RawWord) -> bool {
    suspender.as_small().is_some_and(|n| n < 0)
}

/// Evaluates `dreamvm_debug:*` BIFs inside the scheduler kernel. Charlist and
/// UTF-8 binary context labels admit up to 512 Unicode scalar values. Lineage
/// reports token senders or unambiguous recent flight candidates.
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
            | ("arm_lineage", 2)
            | ("lineage", 1)
            | ("arm_context", 2)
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
        ("freeze", 2) => freeze_scope(env, kctx, pc, reds, arity, DEFAULT_FREEZE_LEASE_MS),
        ("freeze", 3) => {
            let Some(ms) = env.regs[2].as_small().filter(|&m| m > 0) else {
                return Some(badarg(env, pc, reds, fname, arity));
            };
            freeze_scope(env, kctx, pc, reds, arity, ms as u64)
        }
        ("thaw", 1) => thaw_lease(env, kctx, pc, reds),
        ("guardrails", 0) => list_guardrails(env, kctx),
        ("arm_lineage", 2) => arm_lineage(env, kctx, pc, reds),
        ("lineage", 1) => lineage_get(env, kctx, pc, reds),
        ("arm_context", 2) => arm_context_rule_or_pid(env, kctx, pc, reds),
        _ => unreachable!(),
    })
}

/// Evaluates `dreamvm:*` provenance/context BIFs (`dreamvm:context/1`, `dreamvm:context_info/1`,
/// `dreamvm:incident_info/1`). Charlist and UTF-8 binary labels admit up to
/// 512 Unicode scalar values.
pub fn try_eval_dreamvm_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    match (fname, arity) {
        ("context", 1) => Some(arm_context_current(env, kctx, pc, reds, ("dreamvm", fname))),
        ("context_info", 1) => Some(get_context_info(env, kctx, pc, reds, ("dreamvm", fname))),
        ("incident_info", 1) => Some(get_incident_info(env, kctx, pc, reds, ("dreamvm", fname))),
        _ => None,
    }
}

fn badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> BifResult {
    badarg_at(env, pc, reds, ("dreamvm_debug", fname), arity)
}

fn badarg_at(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    (module, function): (&str, &str),
    arity: u8,
) -> BifResult {
    let atoms = env.atoms.expect("a BIF call has an atom table");
    let m = atoms.intern(module);
    let f = atoms.intern(function);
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
            Err(gap) => crate::beam_ops::alloc_elided_gap_gc(env, gap),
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

    env.saved_words.push(frames_list);
    let dropped = alloc_u64_gc(env, dropped);
    let frames_list = env.saved_words.pop().unwrap_or(RawWord::nil());
    alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("armed")),
                RawWord::atom(if armed { ATOM_TRUE } else { ATOM_FALSE }),
            ),
            (RawWord::atom(atoms.intern("dropped")), dropped),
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
                let size = dreamvm_core_heap::term_cmp::map_size(read, opts_w)?;
                let head_found = dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    Some(atoms),
                    opts_w,
                    head_key,
                    None,
                )
                .ok()
                .flatten();
                let tail_found = dreamvm_core_heap::term_cmp::map_get_general(
                    read,
                    Some(atoms),
                    opts_w,
                    tail_key,
                    None,
                )
                .ok()
                .flatten();
                let known = head_found.is_some() as usize + tail_found.is_some() as usize;
                if known != size {
                    return None;
                }
                let h = match head_found {
                    Some(w) => w.as_small().filter(|&n| (1..=256).contains(&n))? as usize,
                    None => SHADOW_HEAD_CAP,
                };
                let t = match tail_found {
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
                crate::cluster::update_jit_exclude_gate(kctx.gates, Some(cold));
                cold.shadow_ring = None;
                cold.shadow_backtrace_depth = None;
            }
            _ => unreachable!(),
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
            crate::cluster::update_jit_exclude_gate(kctx.gates, Some(cold));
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
    // A module whose last line was cleared can keep its woven twin dormant; only a
    // module with armed lines runs instrumented code.
    let inst = !lines.is_empty() && cs.has_cow_instrumented(mod_atom);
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
    arity: u8,
    lease_ms: u64,
) -> BifResult {
    let (spec, scope_w) = (env.regs[0], env.regs[1]);
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return badarg(env, pc, reds, "freeze", arity);
    };
    let Some(scope_atom) = scope_w.as_atom() else {
        return badarg(env, pc, reds, "freeze", arity);
    };
    let scope = match atoms.resolve(scope_atom).as_deref() {
        Some("process") => FreezeScope::Process,
        Some("tree") => FreezeScope::Tree,
        Some("node") => FreezeScope::Node,
        _ => return badarg(env, pc, reds, "freeze", arity),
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
                return badarg(env, pc, reds, "freeze", arity);
            };
            let Some(t) = target_opt else {
                return Ok(RawWord::atom(atoms.intern("noproc")));
            };
            if t == env.self_pid {
                return badarg(env, pc, reds, "freeze", arity);
            }
            vec![t]
        }
        FreezeScope::Tree => {
            let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
                return badarg(env, pc, reds, "freeze", arity);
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
    if !lease_id_fits(lease_id) {
        // Its token would repeat an earlier one and `thaw/1` could not name it.
        let _ = kctx.dir.debug_freezes.thaw_lease(lease_id);
        return Ok(alloc_tuple_gc(
            env,
            &[
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(atoms.intern("system_limit")),
            ],
        ));
    }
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
        // Release through the same buffered event list as the freeze
        // admission: a thaw inside the freeze's turn then reaches the target
        // after its Monitor, and the demonitor never releases a suspension
        // that is still only buffered.
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target,
            signal: SignalEnvelope::Suspend(SuspendSignal::Demonitor { suspender }),
            dead_reply: None,
        });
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

/// A diagnostic integer as a BEAM small integer: its low 60 bits. Context IDs
/// (below [`dreamvm_core_actor::CONTEXT_ID_LIMIT`]), hop serials and
/// timestamps fit whole; the 64-bit message and state digests appear as
/// 60-bit fingerprints.
fn diag_small(value: u64) -> RawWord {
    RawWord::small((value & 0x0FFF_FFFF_FFFF_FFFF) as i64)
}

/// Builds `#{armed => Bool, entries => [...]}` for `dreamvm_debug:lineage/1`.
/// `msg_hash`, `pre_digest` and `post_digest` are 60-bit fingerprints of the
/// recorded 64-bit digests. A sender is taken from a delivered trace token or
/// inferred from recent flight records with a single candidate. Ambiguous or
/// absent evidence yields `unknown`.
pub(crate) fn build_lineage_map(env: &mut InterpTurnEnv<'_, '_>, armed_gate: bool) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::nil();
    };
    let entries = env
        .cold_suspended
        .as_deref()
        .and_then(|c| c.state_lineage.as_deref())
        .map_or_else(
            Vec::new,
            dreamvm_core_actor::StateLineageRing::ordered_entries,
        );
    let armed = armed_gate
        || env
            .cold_suspended
            .as_deref()
            .is_some_and(|c| c.state_lineage.is_some());

    let base = env.saved_words.len();
    for e in &entries {
        let sender_w = if e.sender_pid.as_pid().is_some() {
            e.sender_pid
        } else {
            RawWord::atom(atoms.intern("unknown"))
        };
        let m = alloc_flatmap_gc(
            env,
            &[
                (
                    RawWord::atom(atoms.intern("msg_hash")),
                    diag_small(e.msg_summary_hash),
                ),
                (
                    RawWord::atom(atoms.intern("post_digest")),
                    diag_small(e.post_state_digest),
                ),
                (
                    RawWord::atom(atoms.intern("pre_digest")),
                    diag_small(e.pre_state_digest),
                ),
                (RawWord::atom(atoms.intern("sender")), sender_w),
                (RawWord::atom(atoms.intern("ts_ns")), diag_small(e.ts_ns)),
            ],
        );
        env.saved_words.push(m);
    }
    let count = entries.len();
    let mut list = RawWord::nil();
    for idx in (0..count).rev() {
        env.saved_words.push(list);
        let elem = env.saved_words[base + idx];
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, elem, prev);
    }
    env.saved_words.truncate(base);

    alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("armed")),
                RawWord::atom(if armed { ATOM_TRUE } else { ATOM_FALSE }),
            ),
            (RawWord::atom(atoms.intern("entries")), list),
        ],
    )
}

fn arm_lineage(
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
        return badarg(env, pc, reds, "arm_lineage", 2);
    };
    let atoms = env.atoms.expect("atom table");
    let noproc = RawWord::atom(atoms.intern("noproc"));
    let Ok(target_opt) = resolve_target_pid(kctx, spec) else {
        return badarg(env, pc, reds, "arm_lineage", 2);
    };
    let Some(target) = target_opt else {
        return Ok(noproc);
    };
    if target == env.self_pid {
        let cold = env
            .cold_suspended
            .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
        if on {
            *kctx.gates |= gate_bits::STATE_LINEAGE | gate_bits::JIT_EXCLUDE;
            if cold.state_lineage.is_none() {
                cold.state_lineage = Some(Box::new(dreamvm_core_actor::StateLineageRing::new()));
            }
        } else {
            *kctx.gates &= !gate_bits::STATE_LINEAGE;
            crate::cluster::update_jit_exclude_gate(kctx.gates, Some(cold));
            cold.state_lineage = None;
        }
        return Ok(RawWord::atom(ATOM_OK));
    }
    if !kctx.dir.is_alive(target) {
        return Ok(noproc);
    }
    kctx.events.push(KernelTurnEvent::TargetRequest {
        target,
        signal: SignalEnvelope::DebugControl(DebugControlOp::ArmStateLineage { on }),
        dead_reply: None,
    });
    Ok(RawWord::atom(ATOM_OK))
}

fn lineage_get(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> BifResult {
    let spec = env.regs[0];
    let atoms = env.atoms.expect("atom table");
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
        return badarg(env, pc, reds, "lineage", 1);
    };
    let Some(target) = target_opt else {
        return Ok(noproc);
    };
    if target == env.self_pid {
        let armed = (*kctx.gates & gate_bits::STATE_LINEAGE) != 0;
        let map = build_lineage_map(env, armed);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), map]));
    }
    Err(crate::cluster::park_on_target_answer(
        env,
        kctx,
        pc,
        reds,
        target,
        DetachedTerm::immediate(RawWord::nil()),
        crate::cluster::LINEAGE_INSPECT_ASK,
    ))
}

/// Binary and charlist labels admit up to 512 Unicode scalar values.
fn read_text_or_atom(env: &InterpTurnEnv<'_, '_>, w: RawWord) -> Option<String> {
    const MAX_LABEL_CHARS: usize = 512;
    let atoms = env.atoms?;
    if let Some(a) = w.as_atom() {
        return atoms.resolve(a);
    }
    env.heap
        .with_turn_read(w, |read, bw| {
            if let Some(bv) = dreamvm_core_heap::binary::read_binary(read, bw) {
                let bytes = bv.as_slice();
                if bytes.len() > 4 * MAX_LABEL_CHARS {
                    return None;
                }
                let label = std::str::from_utf8(bytes).ok()?;
                return (label.chars().count() <= MAX_LABEL_CHARS).then(|| label.to_owned());
            }
            let mut cur = bw;
            let mut out = String::new();
            for _ in 0..MAX_LABEL_CHARS {
                if cur.raw().is_nil() {
                    return Some(out);
                }
                let (h, t) = read.as_cons(cur)?;
                let cp = u32::try_from(h.as_small()?).ok()?;
                out.push(char::from_u32(cp)?);
                cur = t;
            }
            cur.raw().is_nil().then_some(out)
        })
        .flatten()
}

fn arm_context_current(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    invocation: (&str, &str),
) -> BifResult {
    let arg = env.regs[0];
    let Some(atoms) = env.atoms else {
        return badarg_at(env, pc, reds, invocation, 1);
    };
    if arg == RawWord::atom(ATOM_FALSE) || arg == RawWord::atom(atoms.intern("clear")) {
        if let Some(cold) = env.cold_suspended.as_mut() {
            cold.causal_token = None;
            if cold.seq_token.is_none() {
                *kctx.gates &= !gate_bits::SEQ_CAUSAL;
            }
        }
        return Ok(RawWord::atom(ATOM_OK));
    }
    let label = if eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Map, arg) {
        let route_k = RawWord::atom(atoms.intern("route"));
        let route_w = env
            .heap
            .with_turn_read(arg, |read, _| {
                dreamvm_core_heap::term_cmp::map_get_general(read, Some(atoms), arg, route_k, None)
                    .ok()
                    .flatten()
            })
            .flatten();
        match route_w {
            None => "context".to_string(),
            Some(rw) => match read_text_or_atom(env, rw) {
                Some(s) => s,
                None => return badarg_at(env, pc, reds, invocation, 1),
            },
        }
    } else if let Some(s) = read_text_or_atom(env, arg) {
        s
    } else {
        return badarg_at(env, pc, reds, invocation, 1);
    };
    let now_ns = env.timer_wheel.current_ms.saturating_mul(1_000_000);
    let tok = crate::provenance::arm_explicit_context(
        kctx.gates,
        env.cold_suspended,
        kctx.dir,
        atoms,
        label,
        env.self_pid,
        now_ns,
    );
    Ok(alloc_tuple_gc(
        env,
        &[RawWord::atom(ATOM_OK), diag_small(tok.context_id)],
    ))
}

fn arm_context_rule_or_pid(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
) -> BifResult {
    let (target_or_mfa, opts_w) = (env.regs[0], env.regs[1]);
    let Some(atoms) = env.atoms else {
        return badarg(env, pc, reds, "arm_context", 2);
    };
    // Form 1: `{Mod, Fun, Arity}` ingress rule + `RouteOrOpts` (`ttl_ms`, `route`).
    if let Some((m_atom, f_atom, arity)) = env
        .heap
        .with_turn_read(target_or_mfa, |read, bw| {
            if read.tuple_arity(bw)? != 3 {
                return None;
            }
            let m = read.tuple_element_1based(bw, 1)?.as_atom()?;
            let f = read.tuple_element_1based(bw, 2)?.as_atom()?;
            let a = u8::try_from(read.tuple_element_1based(bw, 3)?.as_small()?).ok()?;
            Some((m, f, a))
        })
        .flatten()
    {
        let mut route_label = format!(
            "{}:{}/{}",
            atoms.resolve(m_atom).unwrap_or_default(),
            atoms.resolve(f_atom).unwrap_or_default(),
            arity
        );
        let mut ttl_ms: u64 = 300_000;
        if eval_type_test(env.heap, dreamvm_core_code::TypeTestKind::Map, opts_w) {
            let rk = RawWord::atom(atoms.intern("route"));
            let tk = RawWord::atom(atoms.intern("ttl_ms"));
            let (rw, tw) = env
                .heap
                .with_turn_read(opts_w, |read, _| {
                    let r = dreamvm_core_heap::term_cmp::map_get_general(
                        read,
                        Some(atoms),
                        opts_w,
                        rk,
                        None,
                    )
                    .ok()
                    .flatten();
                    let t = dreamvm_core_heap::term_cmp::map_get_general(
                        read,
                        Some(atoms),
                        opts_w,
                        tk,
                        None,
                    )
                    .ok()
                    .flatten();
                    (r, t)
                })
                .unwrap_or((None, None));
            // An absent option keeps its default; a present one must be valid.
            if let Some(r_word) = rw {
                let Some(s) = read_text_or_atom(env, r_word) else {
                    return badarg(env, pc, reds, "arm_context", 2);
                };
                route_label = s;
            }
            if let Some(t_word) = tw {
                let Some(ms) = t_word.as_small().filter(|&m| m > 0) else {
                    return badarg(env, pc, reds, "arm_context", 2);
                };
                ttl_ms = ms as u64;
            }
        } else if let Some(s) = read_text_or_atom(env, opts_w) {
            route_label = s;
        } else {
            return badarg(env, pc, reds, "arm_context", 2);
        }
        let now_ns = env.timer_wheel.current_ms.saturating_mul(1_000_000);
        let expires_ns = now_ns.saturating_add(ttl_ms.saturating_mul(1_000_000));
        let ingress_tag = atoms.intern(&route_label);
        kctx.dir
            .causal_contexts
            .arm_ingress_rule(dreamvm_core_actor::CausalIngressRule {
                mod_atom: m_atom,
                fun_atom: f_atom,
                arity: Some(arity),
                ingress_label: route_label,
                ingress_tag,
                flags: dreamvm_core_actor::CAUSAL_FLAG_CRASH_REPORT,
                expires_at_ns: expires_ns,
            });
        return Ok(RawWord::atom(ATOM_OK));
    }

    // Form 2: `(PidOrReg, RouteOrFalse)`.
    let noproc = RawWord::atom(atoms.intern("noproc"));
    let Ok(target_opt) = resolve_target_pid(kctx, target_or_mfa) else {
        return badarg(env, pc, reds, "arm_context", 2);
    };
    let Some(target) = target_opt else {
        return Ok(noproc);
    };
    if opts_w == RawWord::atom(ATOM_FALSE) {
        if target == env.self_pid {
            if let Some(c) = env.cold_suspended.as_mut() {
                c.causal_token = None;
                if c.seq_token.is_none() {
                    *kctx.gates &= !gate_bits::SEQ_CAUSAL;
                }
            }
        } else {
            kctx.events.push(KernelTurnEvent::TargetRequest {
                target,
                signal: SignalEnvelope::DebugControl(DebugControlOp::ArmCausal { token: None }),
                dead_reply: None,
            });
        }
        return Ok(RawWord::atom(ATOM_OK));
    }
    let Some(label) = read_text_or_atom(env, opts_w) else {
        return badarg(env, pc, reds, "arm_context", 2);
    };
    let now_ns = env.timer_wheel.current_ms.saturating_mul(1_000_000);
    let ingress_tag = atoms.intern(&label);
    let tok = kctx.dir.causal_contexts.mint_context(
        label,
        ingress_tag,
        dreamvm_core_actor::CAUSAL_FLAG_CRASH_REPORT,
        target,
        now_ns,
    );
    if target == env.self_pid {
        *kctx.gates |= gate_bits::SEQ_CAUSAL;
        env.cold_suspended
            .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
            .causal_token = Some(Box::new(tok));
    } else {
        kctx.events.push(KernelTurnEvent::TargetRequest {
            target,
            signal: SignalEnvelope::DebugControl(DebugControlOp::ArmCausal { token: Some(tok) }),
            dead_reply: None,
        });
    }
    Ok(alloc_tuple_gc(
        env,
        &[RawWord::atom(ATOM_OK), diag_small(tok.context_id)],
    ))
}

fn build_context_record_map(
    env: &mut InterpTurnEnv<'_, '_>,
    rec: &dreamvm_core_actor::CausalContextRecord,
) -> RawWord {
    let atoms = env.atoms.expect("atom table");
    let base = env.saved_words.len();
    for hop in &rec.hops {
        let note_w = alloc_utf8_charlist_gc(env, &hop.note);
        let hm = alloc_flatmap_gc(
            env,
            &[
                (RawWord::atom(atoms.intern("from")), hop.from_pid),
                (RawWord::atom(atoms.intern("note")), note_w),
                (
                    RawWord::atom(atoms.intern("serial")),
                    diag_small(hop.serial),
                ),
                (RawWord::atom(atoms.intern("to")), hop.to_pid),
            ],
        );
        env.saved_words.push(hm);
    }
    let count = rec.hops.len();
    let mut hops_list = RawWord::nil();
    for idx in (0..count).rev() {
        env.saved_words.push(hops_list);
        let elem = env.saved_words[base + idx];
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        hops_list = alloc_cons_gc(env, elem, prev);
    }
    env.saved_words.truncate(base);
    env.saved_words.push(hops_list);
    let route_w = alloc_utf8_charlist_gc(env, &rec.ingress_label);
    let hl = env.saved_words.pop().unwrap_or(RawWord::nil());
    alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("context_id")),
                diag_small(rec.context_id),
            ),
            (RawWord::atom(atoms.intern("hops")), hl),
            (RawWord::atom(atoms.intern("ingress_route")), route_w),
            (RawWord::atom(atoms.intern("origin_pid")), rec.origin_pid),
        ],
    )
}

pub(crate) fn build_process_context_info_reply(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
) -> RawWord {
    let atoms = env.atoms.expect("atom table");
    let Some(tok) = env
        .cold_suspended
        .as_deref()
        .and_then(|c| c.causal_token.as_deref())
        .copied()
    else {
        return RawWord::atom(atoms.intern("undefined"));
    };
    if let Some(rec) = kctx.dir.causal_contexts.get_for_token(&tok) {
        let map = build_context_record_map(env, &rec);
        let serial_k = RawWord::atom(atoms.intern("current_serial"));
        env.saved_words.push(map);
        let cur_map = alloc_flatmap_gc(
            env,
            &[
                (
                    RawWord::atom(atoms.intern("context")),
                    env.saved_words[env.saved_words.len() - 1],
                ),
                (serial_k, diag_small(tok.serial)),
                (RawWord::atom(atoms.intern("parent_pid")), tok.parent_pid),
            ],
        );
        let _ = env.saved_words.pop();
        return alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), cur_map]);
    }
    RawWord::atom(atoms.intern("undefined"))
}

fn get_context_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    invocation: (&str, &str),
) -> BifResult {
    let spec = env.regs[0];
    let Some(atoms) = env.atoms else {
        return badarg_at(env, pc, reds, invocation, 1);
    };
    if let Some(reply) = env
        .cold_suspended
        .as_mut()
        .and_then(|c| c.process_info_reply.take())
    {
        let reply = reply.materialize_into(env.heap);
        return Ok(match crate::cluster::tuple2_elements(env.heap, reply) {
            Some([_, answer]) => answer,
            None => RawWord::atom(atoms.intern("undefined")),
        });
    }
    if spec == RawWord::atom(atoms.intern("self")) || spec == env.self_pid {
        return Ok(build_process_context_info_reply(env, kctx));
    }
    if spec.as_pid().is_some() {
        if !kctx.dir.is_alive(spec) {
            return Ok(RawWord::atom(atoms.intern("undefined")));
        }
        return Err(crate::cluster::park_on_target_answer(
            env,
            kctx,
            pc,
            reds,
            spec,
            DetachedTerm::immediate(RawWord::nil()),
            crate::cluster::CAUSAL_CONTEXT_INSPECT_ASK,
        ));
    }
    if spec == RawWord::atom(atoms.intern("all")) {
        let all = kctx.dir.causal_contexts.recent();
        let base = env.saved_words.len();
        for rec in &all {
            let m = build_context_record_map(env, rec);
            env.saved_words.push(m);
        }
        let count = all.len();
        let mut list = RawWord::nil();
        for idx in (0..count).rev() {
            env.saved_words.push(list);
            let elem = env.saved_words[base + idx];
            let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
            list = alloc_cons_gc(env, elem, prev);
        }
        env.saved_words.truncate(base);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), list]));
    }
    if let Some(cid) = spec.as_small().filter(|&n| n > 0) {
        if let Some(rec) = kctx.dir.causal_contexts.get(cid as u64) {
            let m = build_context_record_map(env, &rec);
            return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), m]));
        }
        return Ok(alloc_tuple_gc(
            env,
            &[
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(atoms.intern("not_found")),
            ],
        ));
    }
    badarg_at(env, pc, reds, invocation, 1)
}

fn build_incident_map(
    env: &mut InterpTurnEnv<'_, '_>,
    inc: &dreamvm_core_actor::IncidentRecord,
) -> RawWord {
    let atoms = env.atoms.expect("atom table");
    // The id is a full `u64`, a bignum above the small-integer range.
    let id_w = alloc_u64_gc(env, inc.id.0);
    env.saved_words.push(id_w);
    let verdict_s = inc.recent_senders_status.verdict_label();
    let verdict_w = alloc_utf8_charlist_gc(env, &verdict_s);
    env.saved_words.push(verdict_w);
    let reason_w = alloc_utf8_charlist_gc(env, &inc.exit_reason);
    env.saved_words.push(reason_w);
    let mut senders_list = RawWord::nil();
    for &spid in inc.recent_senders.iter().rev() {
        env.saved_words.push(senders_list);
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        senders_list = alloc_cons_gc(env, spid, prev);
    }
    env.saved_words.push(senders_list);
    let ingress_w = match &inc.causal_ingress {
        Some(r) => alloc_utf8_charlist_gc(env, r),
        None => RawWord::atom(atoms.intern("undefined")),
    };
    env.saved_words.push(ingress_w);
    let lineage_count = inc.state_lineage.len() as i64;
    let hops_count = inc.causal_hops.len() as i64;
    let ctx_id_w = match inc.causal_token {
        Some(ct) => diag_small(ct.context_id),
        None => RawWord::atom(atoms.intern("undefined")),
    };
    let ing = env.saved_words.pop().unwrap_or(RawWord::nil());
    let sl = env.saved_words.pop().unwrap_or(RawWord::nil());
    let rsn = env.saved_words.pop().unwrap_or(RawWord::nil());
    let vrd = env.saved_words.pop().unwrap_or(RawWord::nil());
    let id = env.saved_words.pop().unwrap_or(RawWord::nil());
    alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("causal_hops_len")),
                RawWord::small(hops_count),
            ),
            (RawWord::atom(atoms.intern("causal_ingress")), ing),
            (RawWord::atom(atoms.intern("context_id")), ctx_id_w),
            (RawWord::atom(atoms.intern("crashed_pid")), inc.crashed_pid),
            (RawWord::atom(atoms.intern("incident_id")), id),
            (
                RawWord::atom(atoms.intern("lineage_len")),
                RawWord::small(lineage_count),
            ),
            (RawWord::atom(atoms.intern("reason")), rsn),
            (RawWord::atom(atoms.intern("recent_senders")), sl),
            (RawWord::atom(atoms.intern("senders_verdict")), vrd),
        ],
    )
}

/// A positive integer that fits `u64`, small or bignum.
fn positive_u64(env: &InterpTurnEnv<'_, '_>, word: RawWord) -> Option<u64> {
    if let Some(small) = word.as_small() {
        return u64::try_from(small).ok().filter(|&n| n > 0);
    }
    env.heap
        .with_turn_read(
            word,
            |read, bw| match dreamvm_core_heap::bigint::read_bigint_limbs(read, bw)? {
                (false, limbs) if limbs.len() == 1 => Some(limbs[0]),
                _ => None,
            },
        )
        .flatten()
        .filter(|&n| n > 0)
}

fn get_incident_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    invocation: (&str, &str),
) -> BifResult {
    let spec = env.regs[0];
    let Some(atoms) = env.atoms else {
        return badarg_at(env, pc, reds, invocation, 1);
    };
    let not_found = |env: &mut InterpTurnEnv<'_, '_>| {
        alloc_tuple_gc(
            env,
            &[
                RawWord::atom(ATOM_ERROR),
                RawWord::atom(atoms.intern("not_found")),
            ],
        )
    };
    if spec == RawWord::atom(atoms.intern("all")) {
        let all = kctx.dir.incidents.recent();
        let base = env.saved_words.len();
        for inc in &all {
            let m = build_incident_map(env, inc);
            env.saved_words.push(m);
        }
        let count = all.len();
        let mut list = RawWord::nil();
        for idx in (0..count).rev() {
            env.saved_words.push(list);
            let elem = env.saved_words[base + idx];
            let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
            list = alloc_cons_gc(env, elem, prev);
        }
        env.saved_words.truncate(base);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), list]));
    }
    let found = if spec == RawWord::atom(atoms.intern("latest")) {
        kctx.dir.incidents.latest()
    } else if let Some(id) = positive_u64(env, spec) {
        kctx.dir.incidents.get(dreamvm_core_actor::IncidentId(id))
    } else {
        return badarg_at(env, pc, reds, invocation, 1);
    };
    Ok(match found {
        Some(inc) => {
            let m = build_incident_map(env, &inc);
            alloc_tuple_gc(env, &[RawWord::atom(ATOM_OK), m])
        }
        None => not_found(env),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_actor::{LocalTimerWheel, MailboxQueue, XRegFile};
    use dreamvm_core_code::{CodeModule, NUM_F_REGS};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_word::{AtomTable, SMALL_MAX};

    /// Runs `check` with the environment of a process that has an empty heap.
    fn with_env(check: impl FnOnce(&mut InterpTurnEnv<'_, '_>)) {
        let atoms = AtomTable::with_bootstrap();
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
            self_pid: RawWord::local_pid(0, 0, 1),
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
        check(&mut env);
    }

    #[test]
    fn a_lease_id_is_issued_only_while_its_suspender_token_stays_unique() {
        assert!(lease_id_fits(1));
        assert!(lease_id_fits((1 << 60) - 1));
        assert!(!lease_id_fits(1 << 60));
        assert!(!lease_id_fits(u64::MAX));
        // The last id that fits still maps to a token of its own and one that is a lease.
        let last = lease_suspender_word((1 << 60) - 1);
        assert!(is_lease_suspender(last));
        assert_ne!(last, lease_suspender_word(1));
        // Past the bound the token would repeat an earlier one.
        assert_eq!(lease_suspender_word(1 << 60), lease_suspender_word(0));
    }

    #[test]
    fn lease_suspender_words_stay_distinct_beyond_32_bits() {
        let ids = [1, 2, 1 + (1 << 32), 2 + (1 << 32), 1 << 40, (1 << 60) - 1];
        let words: Vec<_> = ids.iter().map(|&id| lease_suspender_word(id)).collect();
        for (i, word) in words.iter().enumerate() {
            assert!(is_lease_suspender(*word), "lease {} is not a pid", ids[i]);
            assert_eq!(
                words.iter().filter(|w| *w == word).count(),
                1,
                "lease {} shares its suspender token",
                ids[i]
            );
        }
    }

    #[test]
    fn incident_ids_above_the_small_integer_range_round_trip() {
        with_env(|env| {
            for id in [
                1,
                SMALL_MAX as u64,
                SMALL_MAX as u64 + 1,
                i64::MAX as u64 + 1,
                u64::MAX,
            ] {
                let word = alloc_u64_gc(env, id);
                assert_eq!(positive_u64(env, word), Some(id), "id {id}");
            }
            // Zero and negative integers are not incident ids.
            for rejected in [0, -1, i64::MIN] {
                let word = crate::beam_ops::alloc_i64_gc(env, rejected);
                assert_eq!(positive_u64(env, word), None, "value {rejected}");
            }
            assert_eq!(positive_u64(env, RawWord::nil()), None);
        });
    }
}

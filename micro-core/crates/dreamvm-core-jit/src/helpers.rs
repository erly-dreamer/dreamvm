#![forbid(unsafe_code)]

//! Safe Rust `extern "C"` runtime helper table and turn context (`#![forbid(unsafe_code)]`)
//! invoked by Cranelift-compiled native code after the 6-instruction Zero-Stackmap
//! Pre-Callout Sync (`08-cranelift-full-coverage-jit-spec.md` §2.5).

use dreamvm_core_actor::{
    ActorColdExec, ActorHot, ExecutionHome, LocalTimerWheel, OutboundMsg, TurnKind, TurnOutcome,
};
use dreamvm_core_code::{
    CALL_FRAME_BEAM_MARKER, CallFrame, CatchFrame, CatchKind, CodeModule, CodeServer,
    FAULT_BAD_ARITH, FAULT_BAD_CALL_FRAME, FAULT_BAD_INSN, FAULT_BAD_JUMP_TABLE, FAULT_BAD_MAP_GET,
    FAULT_UNIMPLEMENTED_BEAM_OP, Insn, NO_FAIL_PC, NUM_F_REGS, NUM_X_REGS, Opcode, Reg16,
    TypeTestKind,
};
use dreamvm_core_exec::beam_ops::{
    alloc_float_gc, alloc_tuple_gc, cmp_terms, dispatch_mfa_dynamic, dispatch_mfa_with_ic,
    eq_arith, eq_exact, eval_bif_site, eval_body_binop, eval_body_unop, eval_is_function2,
    eval_type_test, exec_call_fun, exec_catch_end, exec_get_map_elements, exec_has_map_fields,
    exec_make_fun3, exec_put_map, extract_symbolic_trace, extract_trace_class, raise_beam_error,
    raise_or_unwind, read_exact_f64, read_num_as_f64, read_op16, tuple_arity_of,
    unpack_proper_list, write_reg16,
};
use dreamvm_core_exec::interp::{InterpTurnEnv, gc_turn_roots};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_BADMATCH, ATOM_BADRECORD, ATOM_CASE_CLAUSE, ATOM_ERROR,
    ATOM_FUNCTION_CLAUSE, ATOM_IF_CLAUSE, ATOM_INFINITY, ATOM_TRY_CLAUSE, AtomTable,
    ERR_SENTINEL_TAG, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
};

/// 16-byte register-returned turn outcome pair (`(rax, rdx)` on x86-64 System V).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawOutcomePair {
    pub kind: u64,
    pub payload: u64,
}

pub const RAW_KIND_COMPLETED: u64 = TurnKind::Completed as u64;
pub const RAW_KIND_YIELD: u64 = TurnKind::Yield as u64;
pub const RAW_KIND_WAITING_RECV: u64 = TurnKind::WaitingRecv as u64;
pub const RAW_KIND_WAITING_TIMER: u64 = TurnKind::WaitingTimer as u64;
pub const RAW_KIND_TRAP: u64 = TurnKind::Trap as u64;
pub const RAW_KIND_FAULT: u64 = TurnKind::Fault as u64;
/// Internal JIT turn outcome indicating `active_mod_id` switched to another module at `payload = pc`.
pub const RAW_KIND_MODULE_SWITCH: u64 = 6;

impl RawOutcomePair {
    #[inline(always)]
    pub const fn from_turn_outcome(out: TurnOutcome) -> Self {
        Self {
            kind: out.kind as u64,
            payload: out.payload,
        }
    }

    #[inline(always)]
    pub const fn into_turn_outcome(self) -> Option<TurnOutcome> {
        let kind = match self.kind {
            0 => TurnKind::Completed,
            1 => TurnKind::Yield,
            2 => TurnKind::WaitingRecv,
            3 => TurnKind::WaitingTimer,
            4 => TurnKind::Trap,
            5 => TurnKind::Fault,
            _ => return None,
        };
        Some(TurnOutcome {
            kind,
            payload: self.payload,
        })
    }
}

/// Sentinel returned in `rax` when a guard BIF or conditional helper fails (`branch to fail_pc`).
pub const SENTINEL_GUARD_FAIL: u64 = (1 << 8) | ERR_SENTINEL_TAG;
/// Sentinel mask (`bits 0..16`) indicating an intra-module jump to `pc = (rax >> 32) as u32`.
pub const SENTINEL_JUMP_LOCAL_TAG: u64 = (2 << 8) | ERR_SENTINEL_TAG;
/// Sentinel returned in `rax` when the helper populated `ctx.exit_kind` / `ctx.exit_payload`.
pub const SENTINEL_EXIT_TURN: u64 = (3 << 8) | ERR_SENTINEL_TAG;

#[inline(always)]
pub const fn sentinel_jump_local(target_pc: u32) -> u64 {
    SENTINEL_JUMP_LOCAL_TAG | ((target_pc as u64) << 32)
}

/// Unified 4-argument `extern "C"` helper signature `(actor, ctx, a, b) -> u64`.
#[allow(improper_ctypes_definitions)]
pub type JitHelperFn =
    for<'turn, 'code> extern "C" fn(&mut ActorHot, &mut JitTurnCtx<'turn, 'code>, u64, u64) -> u64;

/// Static function-pointer table referenced via `JitTurnCtx::helpers_ptr`.
#[repr(C)]
pub struct JitHelperTable {
    pub gc_alloc: JitHelperFn,
    pub allocate_stack_heap: JitHelperFn,
    pub push_beam_frame: JitHelperFn,
    pub pop_beam_frame: JitHelperFn,
    pub call_ext: JitHelperFn,
    pub call_bif_site: JitHelperFn,
    pub body_binop: JitHelperFn,
    pub body_unop: JitHelperFn,
    pub cmp_or_test: JitHelperFn,
    pub select_jump: JitHelperFn,
    pub raise_clause: JitHelperFn,
    pub exec_complex: JitHelperFn,
}

pub static JIT_HELPERS: JitHelperTable = JitHelperTable {
    gc_alloc: rt_gc_alloc,
    allocate_stack_heap: rt_allocate_stack_heap,
    push_beam_frame: rt_push_beam_frame,
    pop_beam_frame: rt_pop_beam_frame,
    call_ext: rt_call_ext,
    call_bif_site: rt_call_bif_site,
    body_binop: rt_body_binop,
    body_unop: rt_body_unop,
    cmp_or_test: rt_cmp_or_test,
    select_jump: rt_select_jump,
    raise_clause: rt_raise_clause,
    exec_complex: rt_exec_complex,
};

pub struct JitRustEnv<'turn, 'code> {
    pub exec: &'turn mut ActorColdExec,
    pub module: &'code CodeModule,
    pub active_mod_id: u32,
    pub code_server: Option<&'code CodeServer>,
    pub atoms: Option<&'code AtomTable>,
    pub timer_wheel: &'turn mut LocalTimerWheel,
    pub outbox: &'turn mut Vec<OutboundMsg>,
    pub fregs: &'turn mut [f64; NUM_F_REGS],
    pub callout_count: u64,
}

/// Turn-local context passed in `rsi` (`arg1`) to Cranelift-compiled native functions.
/// All machine-code-visible fields sit in the `#[repr(C)]` prefix (`0x00..0x68`).
#[repr(C)]
pub struct JitTurnCtx<'turn, 'code> {
    /// `[0] = young_base`, `[1] = old_base`, `[2] = lit_base`, `[3] = young_base`.
    /// Indexed branchlessly in native code via `space_byte_off = raw_word & 0x18`!
    pub space_ptrs: [*const RawWord; 4],
    pub y_stack_ptr: *mut RawWord,
    pub y_stack_len: usize,
    pub x_ext_ptr: *mut RawWord,
    pub ic_table_ptr: *mut u32,
    pub root_lits_ptr: *const RawWord,
    pub helpers_ptr: *const JitHelperTable,
    pub exit_kind: u64,
    pub exit_payload: u64,
    pub call_depth: u32,
    pub _pad: u32,
    pub rust_env: JitRustEnv<'turn, 'code>,
}

impl<'turn, 'code> JitTurnCtx<'turn, 'code> {
    pub fn new(rust_env: JitRustEnv<'turn, 'code>) -> Self {
        let mut ctx = Self {
            space_ptrs: [core::ptr::null(); 4],
            y_stack_ptr: core::ptr::null_mut(),
            y_stack_len: 0,
            x_ext_ptr: core::ptr::null_mut(),
            ic_table_ptr: core::ptr::null_mut(),
            root_lits_ptr: core::ptr::null(),
            helpers_ptr: &raw const JIT_HELPERS,
            exit_kind: 0,
            exit_payload: 0,
            call_depth: 0,
            _pad: 0,
            rust_env,
        };
        ctx.refresh_raw_views();
        ctx
    }

    /// Re-derives all raw base pointers from `self.rust_env.exec` so Stacked/Tree Borrows
    /// always keep fresh `SharedRW` tags above `self.rust_env.exec` across helper returns!
    #[inline]
    pub fn refresh_raw_views(&mut self) {
        let young_ptr = self.rust_env.exec.heap.young.as_mut_ptr().cast_const();
        let old_ptr = self.rust_env.exec.heap.old.as_ptr();
        let lit_ptr = self.rust_env.exec.heap.lit.as_ptr();
        self.space_ptrs = [young_ptr, old_ptr, lit_ptr, young_ptr];
        self.x_ext_ptr = self.rust_env.exec.x_ext.as_mut_ptr();
        self.root_lits_ptr = self.rust_env.module.root_literals.as_ptr();
        if let ExecutionHome::Beam(beam) = &mut self.rust_env.exec.home {
            self.y_stack_len = beam.saved_words.len();
            self.y_stack_ptr = beam.saved_words.as_mut_ptr();
            self.ic_table_ptr = beam.ic_table.as_mut_ptr();
            self.call_depth = beam.call_frames.len() as u32;
        }
    }

    #[inline(always)]
    fn set_exit(&mut self, kind: u64, payload: u64) -> u64 {
        self.exit_kind = kind;
        self.exit_payload = payload;
        self.refresh_raw_views();
        SENTINEL_EXIT_TURN
    }

    #[inline(always)]
    fn set_exit_outcome(&mut self, out: TurnOutcome) -> u64 {
        self.set_exit(out.kind as u64, out.payload)
    }
}

/// Opens a synchronized `InterpTurnEnv` over `(actor, ctx)`, runs `f`, writes back
/// `actor.x`, `exec.x_ext`, `actor.young_top`, `actor.young_limit`, `actor.y_top`, and
/// refreshes `ctx`'s raw pointers before returning to native JIT code.
fn with_synced_env<R>(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    f: impl FnOnce(&mut InterpTurnEnv<'_, '_>) -> R,
) -> R {
    ctx.rust_env.callout_count = ctx.rust_env.callout_count.wrapping_add(1);
    let out = {
        let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home else {
            unreachable!("JIT requires Beam execution home");
        };
        beam.saved_words
            .resize(actor.y_top as usize, RawWord::nil());
        ctx.rust_env.exec.heap.young_top = actor.young_top as usize;

        let mut regs = [RawWord::nil(); NUM_X_REGS];
        regs[..6].copy_from_slice(&actor.x);
        regs[6..].copy_from_slice(&ctx.rust_env.exec.x_ext);

        let mut active_id = ctx.rust_env.active_mod_id;
        let mut env = InterpTurnEnv {
            self_pid: actor.pid,
            regs: &mut regs,
            fregs: ctx.rust_env.fregs,
            pc: &mut actor.pc,
            reductions_left: &mut actor.reds,
            msg_head: &mut actor.msg_head,
            save_cursor: &mut actor.save_cursor,
            heap: &mut ctx.rust_env.exec.heap,
            mailbox: &mut ctx.rust_env.exec.mailbox,
            call_frames: &mut beam.call_frames,
            catch_frames: &mut beam.catch_frames,
            saved_words: &mut beam.saved_words,
            ic_table: &mut beam.ic_table,
            module: ctx.rust_env.module,
            active_mod_id: &mut active_id,
            code_server: ctx.rust_env.code_server,
            atoms: ctx.rust_env.atoms,
            timer_wheel: ctx.rust_env.timer_wheel,
            outbox: ctx.rust_env.outbox,
        };
        let res = f(&mut env);
        ctx.rust_env.module = env.module;
        ctx.rust_env.active_mod_id = active_id;
        actor.x.copy_from_slice(&regs[..6]);
        ctx.rust_env.exec.x_ext.copy_from_slice(&regs[6..]);
        actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
        actor.young_limit = ctx.rust_env.exec.heap.young.len() as u32;
        actor.y_top = beam.saved_words.len() as u32;
        beam.active_mod_id = active_id;
        res
    };
    ctx.refresh_raw_views();
    out
}

fn finish_unwind_result(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    entry_mod_id: u32,
    unwind_res: Result<usize, TurnOutcome>,
) -> u64 {
    match unwind_res {
        Ok(handler_pc) => {
            if ctx.rust_env.active_mod_id == entry_mod_id {
                sentinel_jump_local(handler_pc as u32)
            } else {
                actor.pc = handler_pc as u32;
                ctx.set_exit(RAW_KIND_MODULE_SWITCH, handler_pc as u64)
            }
        }
        Err(out) => ctx.set_exit_outcome(out),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_gc_alloc(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    need_words: u64,
    _unused: u64,
) -> u64 {
    with_synced_env(actor, ctx, |env| {
        gc_turn_roots(env, None, need_words as usize);
    });
    0
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_allocate_stack_heap(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    stack_need: u64,
    heap_need: u64,
) -> u64 {
    with_synced_env(actor, ctx, |env| {
        let sn = stack_need as usize;
        let hn = heap_need as usize;
        if sn > 0 {
            env.saved_words
                .resize(env.saved_words.len() + sn, RawWord::nil());
        }
        if hn > 0 && env.heap.young_top + hn > env.heap.young.len() {
            gc_turn_roots(env, None, hn);
        }
    });
    0
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_push_beam_frame(
    _actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    ret_pc: u64,
    saved_base_y: u64,
) -> u64 {
    ctx.rust_env.callout_count = ctx.rust_env.callout_count.wrapping_add(1);
    let mod_id = ctx.rust_env.active_mod_id;
    if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
        beam.call_frames.push(CallFrame {
            caller_mod_id: mod_id,
            ret_pc: ret_pc as u32,
            saved_base: saved_base_y as u32,
            ret_dst: CALL_FRAME_BEAM_MARKER,
            saved_count: 0,
        });
    }
    ctx.refresh_raw_views();
    0
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_pop_beam_frame(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    ret_val_raw: u64,
    _current_pc: u64,
) -> u64 {
    ctx.rust_env.callout_count = ctx.rust_env.callout_count.wrapping_add(1);
    let ret_val = RawWord(ret_val_raw);
    let entry_mod_id = ctx.rust_env.active_mod_id;
    let popped = if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
        beam.call_frames.pop()
    } else {
        None
    };

    let Some(frame) = popped else {
        return ctx.set_exit_outcome(TurnOutcome::completed(ret_val));
    };

    if frame.ret_dst != CALL_FRAME_BEAM_MARKER {
        // Synthetic `CallLocal` frame: restore `saved_count` X registers from `saved_words`.
        let ok = with_synced_env(actor, ctx, |env| {
            let base = frame.saved_base as usize;
            let count = (frame.saved_count as usize).min(NUM_X_REGS);
            let Some(saved) = env.saved_words.get(base..base + count) else {
                return false;
            };
            env.regs[..count].copy_from_slice(saved);
            env.saved_words.truncate(base);
            env.regs[(frame.ret_dst as usize) & 0xF] = ret_val;
            true
        });
        if !ok {
            return ctx.set_exit_outcome(TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
        }
    } else {
        actor.x[0] = ret_val;
    }

    if frame.caller_mod_id == entry_mod_id {
        ctx.refresh_raw_views();
        sentinel_jump_local(frame.ret_pc)
    } else {
        if let Some(cs) = ctx.rust_env.code_server
            && let Some(caller_mod) = cs.get_by_id(frame.caller_mod_id)
        {
            ctx.rust_env.module = caller_mod;
        }
        ctx.rust_env.active_mod_id = frame.caller_mod_id;
        if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
            beam.active_mod_id = frame.caller_mod_id;
        }
        actor.pc = frame.ret_pc;
        ctx.set_exit(RAW_KIND_MODULE_SWITCH, frame.ret_pc as u64)
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_call_ext(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_ext_and_tail: u64,
    current_pc: u64,
) -> u64 {
    let ext_idx = (packed_ext_and_tail & 0xFFFF_FFFF) as usize;
    let is_tail = (packed_ext_and_tail >> 32) != 0;
    let pc = current_pc as usize;
    let entry_mod_id = ctx.rust_env.active_mod_id;

    let res = with_synced_env(actor, ctx, |env| -> Result<Option<usize>, TurnOutcome> {
        let Some(&ext) = env.module.ext_calls.get(ext_idx) else {
            return Err(TurnOutcome::fault(FAULT_BAD_INSN));
        };
        let resolved_target = if let Some(cs) = env.code_server {
            let epoch = cs.epoch();
            let ic = &env.module.export_ics[ext.export_ic_idx as usize];
            if let Some(hit) = ic.probe(epoch) {
                Some(hit)
            } else if let Some((target_id, entry_pc)) =
                cs.resolve_export(ext.mod_atom, ext.fun_atom, ext.arity)
            {
                ic.populate(epoch, target_id, entry_pc);
                Some((target_id, entry_pc))
            } else {
                None
            }
        } else if ext.mod_atom == env.module.name_atom {
            env.module
                .find_export(ext.fun_atom, ext.arity)
                .map(|entry_pc| (*env.active_mod_id, entry_pc))
        } else {
            None
        };

        if let Some((target_mod_id, entry_pc)) = resolved_target {
            if !is_tail {
                env.call_frames.push(CallFrame {
                    caller_mod_id: *env.active_mod_id,
                    ret_pc: (pc + 1) as u32,
                    saved_base: env.saved_words.len() as u32,
                    ret_dst: CALL_FRAME_BEAM_MARKER,
                    saved_count: 0,
                });
            }
            if target_mod_id != *env.active_mod_id
                && let Some(cs) = env.code_server
                && let Some(next_mod) = cs.get_by_id(target_mod_id)
            {
                env.module = next_mod;
                *env.active_mod_id = target_mod_id;
            }
            *env.reductions_left = env.reductions_left.saturating_sub(1);
            Ok(Some(entry_pc as usize))
        } else {
            let bif_ic = env.module.bif_ics.get(ext.bif_ic_idx as usize);
            let mut reds = *env.reductions_left;
            let r = dispatch_mfa_with_ic(
                env,
                pc,
                &mut reds,
                ext.mod_atom,
                ext.fun_atom,
                ext.arity,
                is_tail,
                bif_ic,
            );
            *env.reductions_left = reds;
            r
        }
    });

    match res {
        Ok(Some(next_pc)) => {
            if ctx.rust_env.active_mod_id != entry_mod_id {
                actor.pc = next_pc as u32;
                ctx.set_exit(RAW_KIND_MODULE_SWITCH, next_pc as u64)
            } else if next_pc == pc + 1 && !is_tail {
                0
            } else if actor.reds == 0 {
                actor.pc = next_pc as u32;
                ctx.set_exit_outcome(TurnOutcome::YIELD)
            } else {
                sentinel_jump_local(next_pc as u32)
            }
        }
        Ok(None) => 0,
        Err(out) => ctx.set_exit_outcome(out),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_call_bif_site(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    site_idx: u64,
    current_pc: u64,
) -> u64 {
    let pc = current_pc as usize;
    let entry_mod_id = ctx.rust_env.active_mod_id;
    let outcome = with_synced_env(actor, ctx, |env| {
        let Some(&site) = env.module.bif_sites.get(site_idx as usize) else {
            return Err(Err(TurnOutcome::fault(FAULT_BAD_INSN)));
        };
        match eval_bif_site(env, &site) {
            Ok(val) => Ok(val),
            Err(reason_word) => {
                if site.fail_pc != NO_FAIL_PC {
                    Err(Ok(usize::MAX))
                } else {
                    let reds = *env.reductions_left;
                    Err(raise_beam_error(env, pc, reds, ATOM_ERROR, reason_word))
                }
            }
        }
    });

    match outcome {
        Ok(val) => val.0,
        Err(Ok(usize::MAX)) => SENTINEL_GUARD_FAIL,
        Err(unwind_res) => finish_unwind_result(actor, ctx, entry_mod_id, unwind_res),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_body_binop(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_op_and_pc: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = (packed_op_and_pc & 0xFF) as u8;
    let pc = (packed_op_and_pc >> 32) as usize;
    let insn = Insn(insn_raw);
    let code = match op_byte {
        v if v == Opcode::BAdd as u8 => Opcode::BAdd,
        v if v == Opcode::BSub as u8 => Opcode::BSub,
        v if v == Opcode::BMul as u8 => Opcode::BMul,
        v if v == Opcode::BDiv as u8 => Opcode::BDiv,
        v if v == Opcode::BRem as u8 => Opcode::BRem,
        v if v == Opcode::BBand as u8 => Opcode::BBand,
        v if v == Opcode::BBor as u8 => Opcode::BBor,
        v if v == Opcode::BBxor as u8 => Opcode::BBxor,
        v if v == Opcode::BBsl as u8 => Opcode::BBsl,
        _ => Opcode::BBsr,
    };
    let entry_mod_id = ctx.rust_env.active_mod_id;
    let res = with_synced_env(actor, ctx, |env| {
        let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
        let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
        match eval_body_binop(env, code, lhs, rhs) {
            Ok(val) => Ok(val),
            Err(reason_atom) => {
                let reds = *env.reductions_left;
                Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(reason_atom),
                ))
            }
        }
    });
    match res {
        Ok(val) => val.0,
        Err(unwind_res) => finish_unwind_result(actor, ctx, entry_mod_id, unwind_res),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_body_unop(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_op_and_pc: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = (packed_op_and_pc & 0xFF) as u8;
    let pc = (packed_op_and_pc >> 32) as usize;
    let insn = Insn(insn_raw);
    let code = if op_byte == Opcode::BNeg as u8 {
        Opcode::BNeg
    } else {
        Opcode::BBnot
    };
    let entry_mod_id = ctx.rust_env.active_mod_id;
    let res = with_synced_env(actor, ctx, |env| {
        let arg = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
        match eval_body_unop(env, code, arg) {
            Ok(val) => Ok(val),
            Err(reason_atom) => {
                let reds = *env.reductions_left;
                Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(reason_atom),
                ))
            }
        }
    });
    match res {
        Ok(val) => val.0,
        Err(unwind_res) => finish_unwind_result(actor, ctx, entry_mod_id, unwind_res),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_cmp_or_test(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    op_byte_u64: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = op_byte_u64 as u8;
    let insn = Insn(insn_raw);
    let pass = with_synced_env(actor, ctx, |env| match op_byte {
        x if x == Opcode::BIsType as u8 => {
            let Some(kind) = TypeTestKind::from_u8(insn.flags_u8()) else {
                return false;
            };
            let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            eval_type_test(env.heap, kind, val)
        }
        x if x == Opcode::BIsFunction2 as u8 => {
            let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let arity_w = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            eval_is_function2(env.heap, val, arity_w, env.module, env.code_server)
        }
        x if x == Opcode::BIsEqExact as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            eq_exact(env.heap, lhs, rhs)
        }
        x if x == Opcode::BIsNeExact as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            !eq_exact(env.heap, lhs, rhs)
        }
        x if x == Opcode::BIsEq as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            eq_arith(env.heap, lhs, rhs)
        }
        x if x == Opcode::BIsNe as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            !eq_arith(env.heap, lhs, rhs)
        }
        x if x == Opcode::BIsLt as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            cmp_terms(env.heap, env.atoms, lhs, rhs) == core::cmp::Ordering::Less
        }
        x if x == Opcode::BIsGe as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            cmp_terms(env.heap, env.atoms, lhs, rhs) != core::cmp::Ordering::Less
        }
        x if x == Opcode::BHasMapFields as u8 => {
            let Some(desc) = env.module.map_ops.get(insn.imm_u32() as usize) else {
                return false;
            };
            exec_has_map_fields(env, insn.op_a16(), desc)
        }
        _ => false,
    });
    u64::from(pass)
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_select_jump(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_kind_and_idx: u64,
    val_raw: u64,
) -> u64 {
    let is_tuple_arity = (packed_kind_and_idx >> 32) != 0;
    let jt_idx = (packed_kind_and_idx & 0xFFFF_FFFF) as usize;
    let val = RawWord(val_raw);
    let target_opt = with_synced_env(actor, ctx, |env| {
        let jt = env.module.jump_tables.get(jt_idx)?;
        if is_tuple_arity {
            Some(match tuple_arity_of(env.heap, val) {
                Some(arity) => jt.resolve_tuple_arity(arity),
                None => jt.resolve(RawWord::NON_VALUE),
            })
        } else {
            Some(jt.resolve(val))
        }
    });
    match target_opt {
        Some(target_pc) => sentinel_jump_local(target_pc),
        None => ctx.set_exit_outcome(TurnOutcome::fault(FAULT_BAD_JUMP_TABLE)),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_raise_clause(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_op_and_pc: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = (packed_op_and_pc & 0xFF) as u8;
    let pc = (packed_op_and_pc >> 32) as usize;
    let insn = Insn(insn_raw);
    let entry_mod_id = ctx.rust_env.active_mod_id;
    let unwind_res = with_synced_env(actor, ctx, |env| {
        let reds = *env.reductions_left;
        let reason = match op_byte {
            x if x == Opcode::BFuncInfo as u8 => RawWord::atom(ATOM_FUNCTION_CLAUSE),
            x if x == Opcode::BIfEnd as u8 => RawWord::atom(ATOM_IF_CLAUSE),
            x if x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BTryCaseEnd as u8 =>
            {
                let tag = if op_byte == Opcode::BBadmatch as u8 {
                    ATOM_BADMATCH
                } else if op_byte == Opcode::BCaseEnd as u8 {
                    ATOM_CASE_CLAUSE
                } else if op_byte == Opcode::BBadrecord as u8 {
                    ATOM_BADRECORD
                } else {
                    ATOM_TRY_CLAUSE
                };
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                alloc_tuple_gc(env, &[RawWord::atom(tag), val])
            }
            x if x == Opcode::BFconv as u8
                || x == Opcode::BFload as u8
                || x == Opcode::BFdiv as u8 =>
            {
                RawWord::atom(ATOM_BADARITH)
            }
            x if x == Opcode::AddSmall as u8 || x == Opcode::SubSmall as u8 => {
                return Err(TurnOutcome::fault(FAULT_BAD_ARITH));
            }
            _ => RawWord::atom(ATOM_BADARG),
        };
        raise_beam_error(env, pc, reds, ATOM_ERROR, reason)
    });
    finish_unwind_result(actor, ctx, entry_mod_id, unwind_res)
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_exec_complex(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    current_pc: u64,
    insn_raw: u64,
) -> u64 {
    let pc = current_pc as usize;
    let insn = Insn(insn_raw);
    let entry_mod_id = ctx.rust_env.active_mod_id;

    let step = with_synced_env(actor, ctx, |env| -> Result<usize, TurnOutcome> {
        let mut reds = *env.reductions_left;
        match insn.op_byte() {
            x if x == Opcode::BPutTuple as u8 => {
                let dst = insn.reg_a16();
                let Some(desc) = env.module.tuple_builds.get(insn.imm_u32() as usize) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                };
                let mut elems = Vec::with_capacity(desc.elems.len());
                for &op in &*desc.elems {
                    elems.push(read_op16(env.regs, env.saved_words, env.module, op));
                }
                let tup = alloc_tuple_gc(env, &elems);
                write_reg16(env.regs, env.saved_words, dst, tup);
                Ok(pc + 1)
            }
            x if x == Opcode::BUpdateRecord as u8 => {
                let dst = insn.reg_a16();
                let Some(desc) = env.module.update_records.get(insn.imm_u32() as usize) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                };
                let src = read_op16(env.regs, env.saved_words, env.module, desc.src);
                let orig_elems = env
                    .heap
                    .with_turn_read(src, |read, _| {
                        let s = read.space_slice(src.0);
                        let idx = src.ptr_index();
                        let hdr = s.get(idx)?.0;
                        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                            return None;
                        }
                        let arity = RawWord::header_payload(hdr);
                        Some(s.get(idx + 1..idx + 1 + arity)?.to_vec())
                    })
                    .flatten();
                let Some(mut elems) = orig_elems else {
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                };
                for &(offset_1based, val_op) in &*desc.updates {
                    if let Some(pos0) = (offset_1based as usize).checked_sub(1)
                        && let Some(slot) = elems.get_mut(pos0)
                    {
                        *slot = read_op16(env.regs, env.saved_words, env.module, val_op);
                    }
                }
                let updated = alloc_tuple_gc(env, &elems);
                write_reg16(env.regs, env.saved_words, dst, updated);
                Ok(pc + 1)
            }
            x if x == Opcode::BMakeFun3 as u8 => {
                if !exec_make_fun3(env, insn.reg_a16(), insn.imm_u32() as usize) {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                }
                Ok(pc + 1)
            }
            x if x == Opcode::BCallFun as u8 => {
                let call_arity = insn.flags_u8();
                let fun_w = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let r = exec_call_fun(env, pc, &mut reds, call_arity, fun_w, false)?;
                *env.reductions_left = reds;
                Ok(r.unwrap_or(pc + 1))
            }
            x if x == Opcode::BApply as u8 => {
                let arity = insn.flags_u8() as usize;
                let is_tail = insn.a16() != 0;
                let mod_w = env.regs.get(arity).copied().unwrap_or(RawWord::nil());
                let fun_w = env.regs.get(arity + 1).copied().unwrap_or(RawWord::nil());
                let (Some(m_atom), Some(f_atom)) = (mod_w.as_atom(), fun_w.as_atom()) else {
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                };
                let r =
                    dispatch_mfa_dynamic(env, pc, &mut reds, m_atom, f_atom, arity as u8, is_tail)?;
                *env.reductions_left = reds;
                Ok(r.unwrap_or(pc + 1))
            }
            x if x == Opcode::BPutMapAssoc as u8 || x == Opcode::BPutMapExact as u8 => {
                let is_exact = x == Opcode::BPutMapExact as u8;
                exec_put_map(
                    env,
                    pc,
                    reds,
                    is_exact,
                    insn.reg_a16(),
                    insn.imm_u32() as usize,
                )
            }
            x if x == Opcode::BGetMapElements as u8 => {
                let Some(desc) = env.module.map_ops.get(insn.imm_u32() as usize) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_MAP_GET));
                };
                match exec_get_map_elements(env, insn.op_a16(), desc) {
                    Some(usize::MAX) => Ok(pc + 1),
                    Some(fail_pc) => Ok(fail_pc),
                    None => Err(TurnOutcome::fault(FAULT_BAD_MAP_GET)),
                }
            }
            x if x == Opcode::BCatch as u8 || x == Opcode::BTry as u8 => {
                let kind = if x == Opcode::BCatch as u8 {
                    CatchKind::LegacyCatch
                } else {
                    CatchKind::StructuredTry
                };
                let y_idx = insn.a16();
                let handler_pc = insn.imm_u32();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(y_idx),
                    RawWord::CATCH_VAL,
                );
                env.catch_frames.push(CatchFrame {
                    kind,
                    mod_id: *env.active_mod_id,
                    handler_pc,
                    call_depth: env.call_frames.len() as u32,
                    y_stack_depth: env.saved_words.len() as u32,
                });
                Ok(pc + 1)
            }
            x if x == Opcode::BCatchEnd as u8 => {
                exec_catch_end(env, insn.a16());
                Ok(pc + 1)
            }
            x if x == Opcode::BTryEnd as u8 => {
                let _ = env.catch_frames.pop();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(insn.a16()),
                    RawWord::nil(),
                );
                Ok(pc + 1)
            }
            x if x == Opcode::BTryCase as u8 => {
                let _ = env.catch_frames.pop();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(insn.a16()),
                    RawWord::nil(),
                );
                env.regs[0] = env.regs[3];
                Ok(pc + 1)
            }
            x if x == Opcode::BRaise as u8 => {
                let trace = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let reason = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let class_atom = extract_trace_class(env.heap, trace).unwrap_or(ATOM_ERROR);
                raise_or_unwind(env, pc, reds, class_atom, reason, Some(trace))
            }
            x if x == Opcode::BRawRaise as u8 => {
                let class_w = env.regs[0];
                let reason = env.regs[1];
                let trace = env.regs[2];
                let Some(class_atom) = class_w.as_atom() else {
                    env.regs[0] = RawWord::atom(ATOM_BADARG);
                    return Ok(pc + 1);
                };
                if unpack_proper_list(env.heap, trace).is_none()
                    && extract_trace_class(env.heap, trace).is_none()
                {
                    env.regs[0] = RawWord::atom(ATOM_BADARG);
                    return Ok(pc + 1);
                }
                raise_or_unwind(env, pc, reds, class_atom, reason, Some(trace))
            }
            x if x == Opcode::BBuildStacktrace as u8 => {
                env.regs[0] = extract_symbolic_trace(env.heap, env.regs[0]);
                Ok(pc + 1)
            }
            x if x == Opcode::BFconv as u8 => {
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let Some(f) = read_num_as_f64(env.heap, src) else {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                };
                env.fregs[dst_fr] = f;
                Ok(pc + 1)
            }
            x if x == Opcode::BFload as u8 => {
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let Some(f) = read_exact_f64(env.heap, src) else {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                };
                env.fregs[dst_fr] = f;
                Ok(pc + 1)
            }
            x if x == Opcode::BFstore as u8 => {
                let src_fr = (insn.b16() as usize) & (NUM_F_REGS - 1);
                let val = env.fregs[src_fr];
                let boxed = alloc_float_gc(env, val);
                write_reg16(env.regs, env.saved_words, insn.reg_a16(), boxed);
                Ok(pc + 1)
            }
            x if x == Opcode::BFdiv as u8 => {
                let dst = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let lhs = env.fregs[(insn.b16() as usize) & (NUM_F_REGS - 1)];
                let rhs = env.fregs[(insn.c16() as usize) & (NUM_F_REGS - 1)];
                if rhs == 0.0 {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                }
                let q = lhs / rhs;
                if !q.is_finite() {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                }
                env.fregs[dst] = q;
                Ok(pc + 1)
            }
            x if x == Opcode::CallLocal as u8 => {
                let ret_dst = insn.a() as u8;
                let save_count = (insn.b_u8() as usize).min(NUM_X_REGS);
                let base = env.saved_words.len() as u32;
                env.saved_words.extend_from_slice(&env.regs[..save_count]);
                env.call_frames.push(CallFrame {
                    caller_mod_id: *env.active_mod_id,
                    ret_pc: (pc + 1) as u32,
                    ret_dst,
                    saved_count: save_count as u8,
                    saved_base: base,
                });
                *env.reductions_left = reds.saturating_sub(1);
                Ok(insn.imm_u32() as usize)
            }
            x if x == Opcode::BBeamSend as u8 => {
                let dst_pid = env.regs[0];
                let msg = env.regs[1];
                env.outbox.push(OutboundMsg {
                    from_pid: env.self_pid,
                    target_pid: dst_pid,
                    payload: msg,
                });
                env.regs[0] = msg;
                *env.reductions_left = reds.saturating_sub(1);
                Ok(pc + 1)
            }
            x if x == Opcode::BLoopRec as u8 => {
                if let Some(msg) = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor) {
                    write_reg16(env.regs, env.saved_words, insn.reg_a16(), msg);
                    Ok(pc + 1)
                } else {
                    Ok(insn.imm_u32() as usize)
                }
            }
            x if x == Opcode::BLoopRecEnd as u8 => {
                *env.save_cursor = env.save_cursor.saturating_add(1);
                *env.reductions_left = reds.saturating_sub(1);
                Ok(insn.imm_u32() as usize)
            }
            x if x == Opcode::BRemoveMessage as u8 => {
                env.mailbox.remove_at_cursor(env.msg_head, env.save_cursor);
                Ok(pc + 1)
            }
            x if x == Opcode::BWait as u8 => {
                *env.pc = insn.imm_u32();
                Err(TurnOutcome::WAITING_RECV)
            }
            x if x == Opcode::BWaitTimeout as u8 => {
                let t_val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                if t_val == RawWord::atom(ATOM_INFINITY) {
                    *env.pc = insn.imm_u32();
                    return Err(TurnOutcome::WAITING_RECV);
                }
                let Some(ms) = t_val.as_small() else {
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                };
                if ms < 0 {
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                }
                if ms == 0 {
                    Ok(pc + 1)
                } else {
                    *env.pc = insn.imm_u32();
                    let tok = env.timer_wheel.schedule(ms as u64, env.self_pid.0);
                    Err(TurnOutcome::waiting_timer(tok.0))
                }
            }
            x if x == Opcode::BTimeout as u8 => {
                *env.save_cursor = 0;
                Ok(pc + 1)
            }
            x if x == Opcode::BNop as u8 => Ok(pc + 1),
            x if x == Opcode::TrapYield as u8 => {
                *env.pc = (pc + 1) as u32;
                Err(TurnOutcome::TRAP)
            }
            x if x == Opcode::BUnimplemented as u8 => {
                Err(TurnOutcome::fault(FAULT_UNIMPLEMENTED_BEAM_OP))
            }
            _ => Err(TurnOutcome::fault(FAULT_BAD_INSN)),
        }
    });

    match step {
        Ok(next_pc) => {
            if ctx.rust_env.active_mod_id != entry_mod_id {
                actor.pc = next_pc as u32;
                ctx.set_exit(RAW_KIND_MODULE_SWITCH, next_pc as u64)
            } else if next_pc == pc + 1 {
                0
            } else if actor.reds == 0 {
                actor.pc = next_pc as u32;
                ctx.set_exit_outcome(TurnOutcome::YIELD)
            } else {
                sentinel_jump_local(next_pc as u32)
            }
        }
        Err(out) => ctx.set_exit_outcome(out),
    }
}

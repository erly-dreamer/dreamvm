//! Single-loop 64-bit `Insn(u64)` bytecode interpreter returning a 16-byte `ScalarPair`
//! `TurnOutcome` by value (in `rax`/`rdx` under the System V AMD64 ABI, `0` `sret`
//! spills), executing both synthetic
//! micro-core streams and lowered OTP 29 `.beam` modules (`SPACE_LITERAL`, `ExportIC`,
//! `MapKeyIC`, `BifIC`, `SelectVal`, `UpdateRecord`, and selective receive).

use core::cmp::Ordering;
use core::hint::cold_path;

use dreamvm_core_actor::MaxHeapReached;
use dreamvm_core_actor::system_monitor::GcWatch;
use dreamvm_core_actor::{
    ColdSuspendedState, LocalTimerWheel, MailboxQueue, OutboundMsg, TurnOutcome,
};
use dreamvm_core_bif::{
    Bif1Id, Bif2Id, Bif3Id, BifErr, RegionOwnerBifExt, bif_binary_part, bif_bs_get_binary_bytes,
    bif_bs_get_u8, bif_bs_get_u16_be, bif_bs_get_u32_be, bif_bs_start_match, bif_bs_test_tail,
    bif_byte_size, bif_element, bif_hd, bif_map_get, bif_map_put, bif_tl, bif_update_map_exact,
};
use dreamvm_core_code::{
    CALL_FRAME_BEAM_MARKER, CallFrame, CatchFrame, CatchKind, CodeModule, CodeServer, ExportLookup,
    FAULT_BAD_ARITH, FAULT_BAD_BS_MATCH, FAULT_BAD_CALL_FRAME, FAULT_BAD_INSN,
    FAULT_BAD_JUMP_TABLE, FAULT_BAD_LITERAL, FAULT_BAD_MAP_GET, FAULT_BAD_PC, FAULT_BAD_TUPLE_ELEM,
    FAULT_MAX_HEAP_KILLED, FAULT_UNIMPLEMENTED_BEAM_OP, Insn, MAX_X_REGS, NO_FAIL_PC, NUM_F_REGS,
    Opcode, Reg16, TypeTestKind, UpdateRecordDesc, WAIT_FOREVER_MS,
};
use dreamvm_core_heap::flatmap::map_get_atom;
use dreamvm_core_heap::literal_pool::ActiveLiteralArea;
use dreamvm_core_heap::region::next_vheap_size;
use dreamvm_core_heap::{MaxHeapSize, OriginAlloc, OverflowScratch, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_BADMATCH, ATOM_BADRECORD, ATOM_CASE_CLAUSE, ATOM_ERROR,
    ATOM_EXIT, ATOM_IF_CLAUSE, ATOM_INFINITY, ATOM_THROW, ATOM_TRY_CLAUSE, AtomTable,
    HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};

use crate::beam_ops::{
    BifSiteOutcome, alloc_float_gc, alloc_tuple_gc, build_stacktrace, check_tagged_tuple,
    cmp_terms, dispatch_mfa_dynamic_with_kernel, dispatch_mfa_with_ic_kernel, eq_arith, eq_exact,
    eval_bif_site_with_kernel, eval_body_binop, eval_body_unop, eval_is_function2, eval_type_test,
    exec_beam_bs_create_bin, exec_beam_bs_general, exec_beam_bs_get_binary,
    exec_beam_bs_get_fast_int, exec_beam_bs_get_pos, exec_beam_bs_init_writable,
    exec_beam_bs_set_pos, exec_beam_bs_start_match, exec_beam_bs_test_tail,
    exec_call_fun_tail_aware, exec_catch_end, exec_get_map_elements, exec_has_map_fields,
    exec_make_fun3, exec_native_record, exec_put_map, exec_recv_marker, extract_trace_class,
    raise_arith_op_error, raise_beam_error, raise_func_info_clause, raise_or_unwind,
    read_exact_f64, read_num_as_f64, read_op16, read_reg16, tail_dealloc_after_call_fun,
    tuple_arity_of, write_reg16,
};
use crate::cluster::{
    ERR_PORT_BUSY_PARK, KernelTurnCtx, emit_beam_send, flush_self_turn_signals, park_on_busy_port,
};

/// Mutable state view passed into `run_turn`.
pub struct InterpTurnEnv<'a, 'code> {
    pub self_pid: RawWord,
    /// The BIF a kernel BIF evaluation is running for, as `(module, function, arity)`.
    /// An `error` it raises gets that BIF's frame and `error_info`, as OTP gives every
    /// BIF exception (`add_stacktrace`'s BIF case in beam_common.c).
    pub raising_bif: Option<(u32, u32, u8)>,
    /// The scheduler's X register file ([`dreamvm_core_actor::XRegFile`]).
    pub regs: &'a mut [RawWord; MAX_X_REGS],
    /// Live register window `X0..X(x_window - 1)`: the registers GC scans and the turn
    /// saves. Everything above it is `nil`. It covers every module the turn has entered.
    pub x_window: usize,
    pub fregs: &'a mut [f64; NUM_F_REGS],
    pub pc: &'a mut u32,
    pub reductions_left: &'a mut u32,
    pub msg_head: &'a mut u32,
    pub save_cursor: &'a mut u32,
    pub heap: &'a mut RegionOwner,
    /// What the collections run since the scheduler last billed them cost
    /// ([`dreamvm_core_actor::ActorColdExec::gc_reductions`]).
    pub gc_reductions: &'a mut u32,
    pub mailbox: &'a mut MailboxQueue,
    pub cold_suspended: &'a mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    pub call_frames: &'a mut Vec<CallFrame, OriginAlloc<Processes>>,
    pub catch_frames: &'a mut Vec<CatchFrame, OriginAlloc<Processes>>,
    pub saved_words: &'a mut Vec<RawWord, OriginAlloc<Processes>>,
    pub young_stack_watermark: &'a mut usize,
    pub ic_table: &'a mut [u32],
    pub module: &'code CodeModule,
    pub active_mod_id: &'a mut u32,
    pub code_server: Option<&'code CodeServer>,
    pub atoms: Option<&'code AtomTable>,
    pub timer_wheel: &'a mut LocalTimerWheel,
    /// Pending cooperative sends. Payloads stay raw coordinates into `heap` until the
    /// driver drains the outbox after the turn, so a collection inside the turn must
    /// visit them as roots (`gc_turn_roots_impl`).
    pub outbox: &'a mut Vec<OutboundMsg>,
}

impl<'code> InterpTurnEnv<'_, 'code> {
    /// The words this process's stack occupies at the end of its heap block in OTP's
    /// layout: the saved `Y` registers, one continuation pointer per frame, and the
    /// `beam_normal_exit` pointer every process starts with (`erl_create_process`).
    #[inline(always)]
    pub fn stack_words(&self) -> usize {
        dreamvm_core_actor::stack_words(self.saved_words, self.call_frames)
    }

    /// Whether the heap currently requests a collection (e.g., binary virtual heap exceeded).
    #[inline]
    pub fn gc_desired(&self) -> bool {
        self.heap.needs_gc
    }

    /// Delivers `payload` as a message onto this process's heap.
    pub fn materialize_message(&mut self, payload: dreamvm_core_actor::DetachedTerm) -> RawWord {
        payload.materialize_message(self.heap)
    }

    /// Whether allocating `need` words on `young` requires a collection first.
    #[inline(always)]
    pub fn heap_lacks(&self, need: usize) -> bool {
        self.heap.needs_gc || self.heap.heap_lacks(need)
    }

    /// Clamps `young_stack_watermark` so it never exceeds the active frame's base or stack top.
    #[inline(always)]
    pub fn clamp_young_stack_watermark(&mut self) {
        let base = self
            .call_frames
            .last()
            .map_or(0, |f| f.saved_base as usize)
            .min(self.saved_words.len());
        if *self.young_stack_watermark > base {
            *self.young_stack_watermark = base;
        }
    }

    /// Makes `module` the running module, widening the live window to cover its registers.
    #[inline(always)]
    pub fn enter_module(&mut self, module: &'code CodeModule) {
        self.module = module;
        self.reserve_x_regs(module.x_regs_needed as usize);
    }

    /// Widens the live window to at least `n` registers. Registers above the old window
    /// are already `nil`, so nothing is cleared.
    #[inline(always)]
    pub fn reserve_x_regs(&mut self, n: usize) {
        self.x_window = self.x_window.max(n.min(MAX_X_REGS));
    }

    /// The live register window.
    #[inline(always)]
    pub fn live_x_regs(&mut self) -> &mut [RawWord] {
        let window = self.x_window.min(MAX_X_REGS);
        &mut self.regs[..window]
    }

    /// Clears every live register from `X(keep)` up (`erlang:hibernate`, GC with a live count).
    #[inline]
    pub fn clear_x_regs_from(&mut self, keep: usize) {
        let window = self.x_window.min(MAX_X_REGS);
        if let Some(dead) = self.regs.get_mut(keep..window) {
            dead.fill(RawWord::nil());
        }
    }
}

/// Fast single-instruction step probe used to verify the by-value `TurnOutcome` return
/// (in `rax`/`rdx` under the System V AMD64 ABI) with zero `sret` spills and zero
/// `panic_bounds_check` calls.
#[inline(always)]
pub fn step_fast_insn(
    regs: &mut [RawWord; MAX_X_REGS],
    pc: &mut u32,
    insns: &[Insn],
) -> TurnOutcome {
    let cur_pc = *pc as usize;
    let Some(&insn) = insns.get(cur_pc) else {
        return TurnOutcome::fault(FAULT_BAD_PC);
    };
    match insn.op_byte() {
        x if x == Opcode::LoadSmall as u8 => {
            regs[insn.a()] = RawWord::small(insn.imm_i32() as i64);
            *pc = (cur_pc + 1) as u32;
            TurnOutcome::YIELD
        }
        x if x == Opcode::AddSmall as u8 => {
            let lhs = regs[insn.b()].0;
            let rhs = regs[insn.c()].0;
            if ((lhs | rhs) & TAG_MASK) != TAG_SMALL {
                return TurnOutcome::fault(FAULT_BAD_ARITH);
            }
            let Some(sum) = (lhs as i64).checked_add(rhs as i64) else {
                return TurnOutcome::fault(FAULT_BAD_ARITH);
            };
            regs[insn.a()] = RawWord(sum as u64);
            *pc = (cur_pc + 1) as u32;
            TurnOutcome::YIELD
        }
        x if x == Opcode::Return as u8 => TurnOutcome::completed(regs[insn.a()]),
        x if x == Opcode::TrapYield as u8 => {
            *pc = (cur_pc + 1) as u32;
            TurnOutcome::TRAP
        }
        _ => TurnOutcome::fault(FAULT_BAD_INSN),
    }
}

/// Single-loop bytecode interpreter executing until completion, wait, trap, fault,
/// or reduction budget exhaustion (`Yield`).
pub fn run_turn(env: &mut InterpTurnEnv<'_, '_>) -> TurnOutcome {
    run_turn_with_kernel(env, None)
}

pub fn run_turn_with_kernel(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> TurnOutcome {
    run_turn_with_kernel_osr(env, kctx, false)
}

/// Like [`run_turn_with_kernel`], but when `allow_osr` is `true`, a loop backedge whose
/// enclosing function already has a published native RX entry (or just reached tier-up warmup)
/// returns `TurnOutcome::YIELD` with remaining `reds > 0` so the JIT driver can switch into
/// native code or claim compilation mid-turn.
pub fn run_turn_with_kernel_osr(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    allow_osr: bool,
) -> TurnOutcome {
    let mut osr_yielded = false;
    run_turn_with_kernel_osr_tracked(env, kctx, allow_osr, &mut osr_yielded)
}

/// Like [`run_turn_with_kernel_osr`], setting `*osr_yielded = true` when the turn returned
/// `TurnOutcome::YIELD` specifically from a loop backedge tier-up / OSR check.
pub fn run_turn_with_kernel_osr_tracked(
    env: &mut InterpTurnEnv<'_, '_>,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
    allow_osr: bool,
    osr_yielded: &mut bool,
) -> TurnOutcome {
    *osr_yielded = false;
    let mut pc = *env.pc as usize;
    let mut reds = *env.reductions_left;
    let boot_suppress = env.code_server.is_some_and(|cs| cs.boot_in_progress());
    let mut backedge_cache: (u32, u32, u32, usize) = (u32::MAX, 0, 0, 0);
    env.reserve_x_regs(env.module.x_regs_needed as usize);
    if !boot_suppress {
        let _ = env.module.note_warmup_call(pc as u32);
    }
    // A BIF that yielded its last turn (`BIF_TRAP`) resumes before anything else.
    if let Some(resumed) = crate::beam_ops::resume_parked_bif(env, &mut reds, kctx.as_deref_mut()) {
        match resumed {
            Ok(Some(next_pc)) => pc = next_pc,
            Ok(None) => pc += 1,
            Err(out) => return out,
        }
    }

    if *env.gc_reductions != 0 {
        bill_collections(env.gc_reductions, &mut reds, env.cold_suspended);
    }

    loop {
        if reds == 0 {
            *env.pc = pc as u32;
            *env.reductions_left = 0;
            return TurnOutcome::YIELD;
        }
        if env.module.cow_line_debug
            && kctx
                .as_deref()
                .is_some_and(|kc| (*kc.gates & dreamvm_core_actor::gate_bits::DEBUG_BREAK) != 0)
            && let Some(line) = env.module.cow_debug_line_at(pc as u32)
            && env
                .code_server
                .is_some_and(|cs| cs.cow_line_breakpoint_armed(env.module.name_atom, line))
        {
            let skip = env
                .cold_suspended
                .as_mut()
                .and_then(|c| c.cow_step_skip.take());
            if skip != Some((*env.active_mod_id, pc as u32)) {
                *env.pc = pc as u32;
                *env.reductions_left = reds;
                return TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: dreamvm_core_code::pack_cow_debug_break_trap_payload(line),
                };
            }
        }
        let Some(&insn) = env.module.insns.get(pc) else {
            *env.pc = pc as u32;
            *env.reductions_left = reds;
            return TurnOutcome::fault(FAULT_BAD_PC);
        };

        match insn.op_byte() {
            // ================================================================
            // Synthetic Micro-Core Fast Opcodes (`1..=34`)
            // ================================================================
            x if x == Opcode::LoadSmall as u8 => {
                env.regs[insn.a()] = RawWord::small(insn.imm_i32() as i64);
                pc += 1;
            }
            x if x == Opcode::LoadAtom as u8 => {
                env.regs[insn.a()] = RawWord::atom(insn.imm_u32());
                pc += 1;
            }
            x if x == Opcode::LoadLiteral as u8 => {
                let Some(&lit) = env.module.root_literals.get(insn.imm_u32() as usize) else {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_LITERAL);
                };
                env.regs[insn.a()] = lit;
                pc += 1;
            }
            x if x == Opcode::Move as u8 => {
                env.regs[insn.a()] = env.regs[insn.b()];
                pc += 1;
            }
            x if x == Opcode::AddSmall as u8 => {
                let lhs = env.regs[insn.b()].0;
                let rhs = env.regs[insn.c()].0;
                if ((lhs | rhs) & TAG_MASK) != TAG_SMALL {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_ARITH);
                }
                let Some(sum) = (lhs as i64).checked_add(rhs as i64) else {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_ARITH);
                };
                env.regs[insn.a()] = RawWord(sum as u64);
                pc += 1;
            }
            x if x == Opcode::SubSmall as u8 => {
                let lhs = env.regs[insn.b()].0;
                let rhs = env.regs[insn.c()].0;
                if ((lhs | rhs) & TAG_MASK) != TAG_SMALL {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_ARITH);
                }
                let Some(diff) = (lhs as i64).checked_sub(rhs as i64) else {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_ARITH);
                };
                env.regs[insn.a()] = RawWord(diff as u64);
                pc += 1;
            }
            x if x == Opcode::Jump as u8 => {
                let target = insn.imm_u32() as usize;
                if target <= pc {
                    reds = reds.saturating_sub(1);
                    if backedge_ready_for_osr(
                        env,
                        kctx.as_deref(),
                        target as u32,
                        reds,
                        allow_osr,
                        boot_suppress,
                        &mut backedge_cache,
                    ) {
                        *osr_yielded = true;
                        *env.pc = target as u32;
                        *env.reductions_left = reds;
                        return TurnOutcome::YIELD;
                    }
                }
                pc = target;
            }
            x if x == Opcode::JumpIfSmallLt as u8 => {
                let lhs = env.regs[insn.a()].0;
                let rhs = env.regs[insn.b()].0;
                if ((lhs | rhs) & TAG_MASK) != TAG_SMALL {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_ARITH);
                }
                if (lhs as i64) < (rhs as i64) {
                    let target = insn.imm_u32() as usize;
                    if target <= pc {
                        reds = reds.saturating_sub(1);
                        if backedge_ready_for_osr(
                            env,
                            kctx.as_deref(),
                            target as u32,
                            reds,
                            allow_osr,
                            boot_suppress,
                            &mut backedge_cache,
                        ) {
                            *osr_yielded = true;
                            *env.pc = target as u32;
                            *env.reductions_left = reds;
                            return TurnOutcome::YIELD;
                        }
                    }
                    pc = target;
                } else {
                    pc += 1;
                }
            }
            x if x == Opcode::JumpIfEq as u8 => {
                if env.regs[insn.a()] == env.regs[insn.b()] {
                    let target = insn.imm_u32() as usize;
                    if target <= pc {
                        reds = reds.saturating_sub(1);
                        if backedge_ready_for_osr(
                            env,
                            kctx.as_deref(),
                            target as u32,
                            reds,
                            allow_osr,
                            boot_suppress,
                            &mut backedge_cache,
                        ) {
                            *osr_yielded = true;
                            *env.pc = target as u32;
                            *env.reductions_left = reds;
                            return TurnOutcome::YIELD;
                        }
                    }
                    pc = target;
                } else {
                    pc += 1;
                }
            }
            x if x == Opcode::SelectValJump as u8 => {
                let val = env.regs[insn.a()];
                let jt_idx = insn.imm_u32() as usize;
                let Some(jt) = env.module.jump_tables.get(jt_idx) else {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_JUMP_TABLE);
                };
                let target = crate::beam_ops::resolve_select_val_jump(env, jt, val) as usize;
                if target <= pc {
                    reds = reds.saturating_sub(1);
                    if backedge_ready_for_osr(
                        env,
                        kctx.as_deref(),
                        target as u32,
                        reds,
                        allow_osr,
                        boot_suppress,
                        &mut backedge_cache,
                    ) {
                        *osr_yielded = true;
                        *env.pc = target as u32;
                        *env.reductions_left = reds;
                        return TurnOutcome::YIELD;
                    }
                }
                pc = target;
            }
            x if x == Opcode::CallLocal as u8 => {
                let ret_dst = insn.a() as u8;
                let save_count = insn.b_u8() as usize;
                let base = env.saved_words.len() as u32;
                env.saved_words.extend_from_slice(&env.regs[..save_count]);
                env.call_frames.push(CallFrame {
                    caller_mod_id: *env.active_mod_id,
                    ret_pc: (pc + 1) as u32,
                    ret_dst,
                    saved_count: save_count as u8,
                    saved_base: base,
                });
                reds = reds.saturating_sub(1);
                pc = insn.imm_u32() as usize;
            }
            x if x == Opcode::Return as u8 => {
                let ret_val = env.regs[insn.a()];
                if let Some(frame) = env.call_frames.pop() {
                    let base = frame.saved_base as usize;
                    let count = frame.saved_count as usize;
                    let Some(saved) = env.saved_words.get(base..base + count) else {
                        return TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
                    };
                    env.regs[..count].copy_from_slice(saved);
                    env.saved_words.truncate(base);
                    env.clamp_young_stack_watermark();
                    env.regs[(frame.ret_dst as usize) & 0xF] = ret_val;
                    pc = frame.ret_pc as usize;
                } else {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return TurnOutcome::completed(ret_val);
                }
            }
            x if x == Opcode::Cons as u8 => {
                let h = env.regs[insn.b()];
                let t = env.regs[insn.c()];
                let cell = match env.heap.try_alloc_cons(h, t) {
                    Some(w) => w,
                    None => {
                        gc_turn_roots_billed(env, None, 2, &mut reds);
                        if has_isolate_quota_refusal(env) {
                            match handle_isolate_quota_refusal(env, pc, reds) {
                                Ok(next_pc) => {
                                    pc = next_pc;
                                    continue;
                                }
                                Err(out) => return out,
                            }
                        }
                        let h2 = env.regs[insn.b()];
                        let t2 = env.regs[insn.c()];
                        alloc_cons_post_gc(env.heap, h2, t2)
                    }
                };
                env.regs[insn.a()] = cell;
                pc += 1;
            }
            x if x == Opcode::Tuple2 as u8 => {
                let a = env.regs[insn.b()];
                let b = env.regs[insn.c()];
                let tup = match env.heap.try_alloc_tuple2(a, b) {
                    Some(w) => w,
                    None => {
                        gc_turn_roots_billed(env, None, 3, &mut reds);
                        if has_isolate_quota_refusal(env) {
                            match handle_isolate_quota_refusal(env, pc, reds) {
                                Ok(next_pc) => {
                                    pc = next_pc;
                                    continue;
                                }
                                Err(out) => return out,
                            }
                        }
                        let a2 = env.regs[insn.b()];
                        let b2 = env.regs[insn.c()];
                        alloc_tuple2_post_gc(env.heap, a2, b2)
                    }
                };
                env.regs[insn.a()] = tup;
                pc += 1;
            }
            x if x == Opcode::GetTupleElem as u8 => {
                let src = env.regs[insn.b()];
                let idx_1based = insn.c_u8() as usize;
                let elem = env
                    .heap
                    .with_turn_read(src, |read, root| {
                        read.tuple_element_1based(root, idx_1based)
                            .map(|bw| bw.raw())
                    })
                    .flatten();
                match elem {
                    Some(val) => {
                        env.regs[insn.a()] = val;
                        pc += 1;
                    }
                    None => {
                        *env.pc = pc as u32;
                        return TurnOutcome::fault(FAULT_BAD_TUPLE_ELEM);
                    }
                }
            }
            x if x == Opcode::MapGetAtomIc as u8 => {
                let map_raw = env.regs[insn.b()];
                let ic_idx = insn.c_u8() as usize;
                let atom_idx = insn.imm_u32();
                let mut scratch_ic = 0u32;
                let ic_slot = env.ic_table.get_mut(ic_idx).unwrap_or(&mut scratch_ic);
                let found = env
                    .heap
                    .with_turn_read(map_raw, |read, root| {
                        map_get_atom(read, root, atom_idx, ic_slot).map(|bw| bw.raw())
                    })
                    .flatten();
                match found {
                    Some(val) => {
                        env.regs[insn.a()] = val;
                        pc += 1;
                    }
                    None => {
                        *env.pc = pc as u32;
                        return TurnOutcome::fault(FAULT_BAD_MAP_GET);
                    }
                }
            }
            x if x == Opcode::MapUpdateExactIc as u8 => {
                let dst = ((insn.0 >> 8) as usize) & 0xF;
                let map_reg = ((insn.0 >> 12) as usize) & 0xF;
                let val_reg = ((insn.0 >> 16) as usize) & 0xF;
                let ic_idx = ((insn.0 >> 20) as usize) & 0xFFF;
                let atom_idx = insn.imm_u32();
                let map_raw = env.regs[map_reg];
                let val_raw = env.regs[val_reg];
                let mut scratch_ic = 0u32;
                let ic_slot = env.ic_table.get_mut(ic_idx).unwrap_or(&mut scratch_ic);
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    let m = ctx.brand_raw(map_raw);
                    let v = ctx.brand_raw(val_raw);
                    bif_update_map_exact(ctx, m, atom_idx, v, ic_slot)
                        .into_result()
                        .map(|val| val.raw())
                }) else {
                    return TurnOutcome::fault(BifErr::SystemLimit as u32);
                };
                match ret {
                    Ok(updated_raw) => {
                        env.regs[dst] = updated_raw;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(err) => {
                        *env.pc = pc as u32;
                        return TurnOutcome::fault(err as u32);
                    }
                }
            }
            x if x == Opcode::CallBif1 as u8 => {
                let dst = insn.a();
                let Some(bif_id) = Bif1Id::from_u8(insn.b_u8()) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let arg0 = env.regs[insn.c()];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    let a0 = ctx.brand_raw(arg0);
                    let r = match bif_id {
                        Bif1Id::Hd => bif_hd(ctx, a0),
                        Bif1Id::Tl => bif_tl(ctx, a0),
                        Bif1Id::ByteSize => bif_byte_size(ctx, a0),
                    };
                    r.into_result().map(|val| val.raw())
                }) else {
                    return TurnOutcome::fault(BifErr::SystemLimit as u32);
                };
                reds = reds.saturating_sub(1);
                match ret {
                    Ok(val_raw) => {
                        env.regs[dst] = val_raw;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(err) => {
                        *env.pc = pc as u32;
                        return TurnOutcome::fault(err as u32);
                    }
                }
            }
            x if x == Opcode::CallBif2 as u8 => {
                let dst = insn.a();
                let Some(bif_id) = Bif2Id::from_u8(insn.b_u8()) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let packed_args = insn.c_u8();
                let arg0 = env.regs[(packed_args & 0xF) as usize];
                let arg1 = env.regs[((packed_args >> 4) & 0xF) as usize];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    let a0 = ctx.brand_raw(arg0);
                    let a1 = ctx.brand_raw(arg1);
                    let r = match bif_id {
                        Bif2Id::Element => bif_element(ctx, a0, a1),
                        Bif2Id::MapGet => bif_map_get(ctx, env.atoms, a0, a1),
                    };
                    r.into_result().map(|val| val.raw())
                }) else {
                    return TurnOutcome::fault(BifErr::SystemLimit as u32);
                };
                reds = reds.saturating_sub(1);
                match ret {
                    Ok(val_raw) => {
                        env.regs[dst] = val_raw;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(err) => {
                        *env.pc = pc as u32;
                        return TurnOutcome::fault(err as u32);
                    }
                }
            }
            x if x == Opcode::CallBif3 as u8 => {
                let dst = insn.a();
                let Some(bif_id) = Bif3Id::from_u8(insn.b_u8()) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let packed = insn.c_u8();
                let arg0 = env.regs[(packed & 0xF) as usize];
                let arg1 = env.regs[((packed >> 4) & 0xF) as usize];
                let arg2 = env.regs[(insn.imm_u32() as usize) & 0xF];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    let a0 = ctx.brand_raw(arg0);
                    let a1 = ctx.brand_raw(arg1);
                    let a2 = ctx.brand_raw(arg2);
                    let r = match bif_id {
                        Bif3Id::BinaryPart => bif_binary_part(ctx, a0, a1, a2),
                        Bif3Id::MapPut => bif_map_put(ctx, env.atoms, a0, a1, a2),
                    };
                    r.into_result().map(|val| val.raw())
                }) else {
                    return TurnOutcome::fault(BifErr::SystemLimit as u32);
                };
                reds = reds.saturating_sub(1);
                match ret {
                    Ok(val_raw) => {
                        env.regs[dst] = val_raw;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(err) => {
                        *env.pc = pc as u32;
                        return TurnOutcome::fault(err as u32);
                    }
                }
            }
            x if x == Opcode::Send as u8 => {
                let dst_pid = env.regs[insn.a()];
                let msg = env.regs[insn.b()];
                if let Some(cs) = env.code_server
                    && !cs.is_sandbox_trusted()
                {
                    let send_blocked = !cs.sandbox_surface().allows_send()
                        || dreamvm_core_bif::CoreBifRegistry::resolve_by_names("erlang", "send", 2)
                            .is_some_and(|s| !cs.is_bif_slot_allowed(s))
                        || env.atoms.is_some_and(|a| {
                            !cs.is_mfa_surface_allowed(
                                a,
                                dreamvm_core_word::ATOM_ERLANG,
                                a.intern("send"),
                                2,
                            )
                        });
                    if send_blocked {
                        let send = env.atoms.map_or(0, |a| a.intern("send"));
                        if let Some(atoms) = env.atoms {
                            crate::beam_ops::notify_sandbox_mfa_denied(
                                atoms,
                                dreamvm_core_word::ATOM_ERLANG,
                                send,
                                2,
                            );
                        }
                        match crate::beam_ops::raise_bif_error_frames(
                            env,
                            pc,
                            reds,
                            RawWord::atom(dreamvm_core_word::ATOM_UNDEF),
                            (dreamvm_core_word::ATOM_ERLANG, send),
                            &[dst_pid, msg],
                            None,
                            None,
                            false,
                        ) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                        continue;
                    }
                }
                let copy_reductions =
                    emit_beam_send(env, kctx.as_deref_mut(), dst_pid, msg).unwrap_or(0);
                reds = reds.saturating_sub(1).saturating_sub(copy_reductions);
                pc += 1;
            }
            x if x == Opcode::RecvPeekOrWait as u8 => {
                if let Some(msg) = env.mailbox.pop_front(env.msg_head, env.save_cursor) {
                    env.regs[insn.a()] = msg;
                    reds = reds.saturating_sub(1);
                    pc += 1;
                } else {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    let timeout_ms = insn.imm_u32();
                    if timeout_ms == WAIT_FOREVER_MS {
                        return TurnOutcome::WAITING_RECV;
                    }
                    let tok = env.timer_wheel.schedule(timeout_ms as u64, env.self_pid.0);
                    return TurnOutcome::waiting_timer(tok.0);
                }
            }
            x if x == Opcode::TrapYield as u8 => {
                *env.pc = (pc + 1) as u32;
                *env.reductions_left = reds.saturating_sub(1);
                return TurnOutcome::TRAP;
            }
            x if x == Opcode::RecvMark as u8 => {
                env.mailbox.recv_mark(insn.a());
                pc += 1;
            }
            x if x == Opcode::RecvSet as u8 => {
                env.mailbox
                    .recv_set(insn.a(), *env.msg_head, env.save_cursor);
                pc += 1;
            }
            x if x == Opcode::RecvPeekCursorOrWait as u8 => {
                if let Some(msg) = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor) {
                    env.regs[insn.a()] = msg;
                    reds = reds.saturating_sub(1);
                    pc += 1;
                } else {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    let timeout_ms = insn.imm_u32();
                    if timeout_ms == WAIT_FOREVER_MS {
                        return TurnOutcome::WAITING_RECV;
                    }
                    let tok = env.timer_wheel.schedule(timeout_ms as u64, env.self_pid.0);
                    return TurnOutcome::waiting_timer(tok.0);
                }
            }
            x if x == Opcode::RecvRemoveCursor as u8 => {
                env.mailbox.remove_at_cursor(env.msg_head, env.save_cursor);
                pc += 1;
            }
            x if x == Opcode::RecvNextCursor as u8 => {
                *env.save_cursor = env.save_cursor.saturating_add(1);
                reds = reds.saturating_sub(1);
                pc = insn.imm_u32() as usize;
            }
            x if x == Opcode::BsStartMatch as u8 => {
                let dst = insn.a();
                let src_raw = env.regs[insn.b()];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    bif_bs_start_match(ctx, ctx.brand_raw(src_raw))
                        .into_result()
                        .map(|v| v.raw())
                }) else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                match ret {
                    Ok(mctx_raw) => {
                        env.regs[dst] = mctx_raw;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(e) => return TurnOutcome::fault(e as u32),
                }
            }
            x if x == Opcode::BsGetU8 as u8 => {
                let dst = insn.a();
                let mctx_raw = env.regs[insn.b()];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    bif_bs_get_u8(ctx, ctx.brand_raw(mctx_raw))
                        .into_result()
                        .map(|v| v.raw())
                }) else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                match ret {
                    Ok(val) => {
                        env.regs[dst] = val;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(e) => return TurnOutcome::fault(e as u32),
                }
            }
            x if x == Opcode::BsGetU16Be as u8 => {
                let dst = insn.a();
                let mctx_raw = env.regs[insn.b()];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    bif_bs_get_u16_be(ctx, ctx.brand_raw(mctx_raw))
                        .into_result()
                        .map(|v| v.raw())
                }) else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                match ret {
                    Ok(val) => {
                        env.regs[dst] = val;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(e) => return TurnOutcome::fault(e as u32),
                }
            }
            x if x == Opcode::BsGetU32Be as u8 => {
                let dst = insn.a();
                let mctx_raw = env.regs[insn.b()];
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    bif_bs_get_u32_be(ctx, ctx.brand_raw(mctx_raw))
                        .into_result()
                        .map(|v| v.raw())
                }) else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                match ret {
                    Ok(val) => {
                        env.regs[dst] = val;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(e) => return TurnOutcome::fault(e as u32),
                }
            }
            x if x == Opcode::BsGetBinaryReg as u8 => {
                let dst = insn.a();
                let mctx_raw = env.regs[insn.b()];
                let Some(len_i64) = env.regs[insn.c()].as_small() else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                if len_i64 < 0 {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                }
                let byte_len = len_i64 as usize;
                let Some((ret, overflow)) = env.heap.with_bif_ctx(|ctx| {
                    bif_bs_get_binary_bytes(ctx, ctx.brand_raw(mctx_raw), byte_len)
                        .into_result()
                        .map(|v| v.raw())
                }) else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                match ret {
                    Ok(sub_raw) => {
                        env.regs[dst] = sub_raw;
                        if let Some(ov) = overflow {
                            gc_turn_roots_billed(env, Some(&ov), 0, &mut reds);
                            if has_isolate_quota_refusal(env) {
                                match handle_isolate_quota_refusal(env, pc, reds) {
                                    Ok(next_pc) => {
                                        pc = next_pc;
                                        continue;
                                    }
                                    Err(out) => return out,
                                }
                            }
                        }
                        pc += 1;
                    }
                    Err(BifErr::SystemLimit) => match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    },
                    Err(e) => return TurnOutcome::fault(e as u32),
                }
            }
            x if x == Opcode::BsJumpIfTailZero as u8 => {
                let mctx_raw = env.regs[insn.a()];
                let Some((at_end_opt, _)) = env
                    .heap
                    .with_bif_ctx(|ctx| bif_bs_test_tail(ctx, ctx.brand_raw(mctx_raw), 0))
                else {
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                };
                match at_end_opt {
                    Some(true) => {
                        pc = insn.imm_u32() as usize;
                    }
                    Some(false) => {
                        pc += 1;
                    }
                    None => return TurnOutcome::fault(FAULT_BAD_BS_MATCH),
                }
            }

            // ================================================================
            // Lowered OTP 29 `.beam` Opcodes (`0x40..=0x9F`)
            // ================================================================
            x if x == Opcode::BAllocate as u8 => {
                let stack_need = insn.a16() as usize;
                let heap_need = insn.b16() as usize;
                let live = insn.c16() as usize;
                let stack_exceeds_max = stack_need > 0
                    && env.cold_suspended.as_ref().is_some_and(|c| {
                        c.max_heap.size > 0
                            && (env.heap.young_top
                                + env.heap.old_top
                                + env.stack_words()
                                + stack_need) as u64
                                > c.max_heap.size
                    });
                if env.heap_lacks(heap_need) || stack_exceeds_max {
                    env.clear_x_regs_from(live);
                    gc_turn_roots_billed(env, None, heap_need, &mut reds);
                }
                if stack_need > 0 && !has_isolate_quota_refusal(env) {
                    reserve_stack_words(env, stack_need);
                }
                if has_isolate_quota_refusal(env) {
                    match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    }
                }
                if stack_need > 0 {
                    let new_len = env.saved_words.len() + stack_need;
                    env.saved_words.resize(new_len, RawWord::nil());
                }
                if exceeds_max_heap_kill(env) {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return TurnOutcome::fault(FAULT_MAX_HEAP_KILLED);
                }
                pc += 1;
            }
            x if x == Opcode::BDeallocate as u8 || x == Opcode::BTrim as u8 => {
                let drop_words = insn.a16() as usize;
                let new_len = env.saved_words.len().saturating_sub(drop_words);
                env.saved_words.truncate(new_len);
                *env.young_stack_watermark = (*env.young_stack_watermark).min(new_len);
                pc += 1;
            }
            x if x == Opcode::BTestHeap as u8 => {
                let heap_need = insn.imm_u32() as usize;
                let live = insn.a16() as usize;
                if env.heap_lacks(heap_need) {
                    env.clear_x_regs_from(live);
                    gc_turn_roots_billed(env, None, heap_need, &mut reds);
                }
                if has_isolate_quota_refusal(env) {
                    match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    }
                }
                if exceeds_max_heap_kill(env) {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return TurnOutcome::fault(FAULT_MAX_HEAP_KILLED);
                }
                pc += 1;
            }
            x if x == Opcode::BInitYreg as u8 => {
                let y_idx = insn.a16() as usize;
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(y_idx as u16),
                    RawWord::nil(),
                );
                pc += 1;
            }
            x if x == Opcode::BMove as u8 => {
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                write_reg16(env.regs, env.saved_words, insn.reg_a16(), val);
                pc += 1;
            }
            x if x == Opcode::BSwap as u8 => {
                let ra = insn.reg_a16();
                let rb = insn.reg_b16();
                let va = read_reg16(env.regs, env.saved_words, ra);
                let vb = read_reg16(env.regs, env.saved_words, rb);
                write_reg16(env.regs, env.saved_words, ra, vb);
                write_reg16(env.regs, env.saved_words, rb, va);
                pc += 1;
            }
            x if x == Opcode::BCall as u8 => {
                env.call_frames.push(CallFrame {
                    caller_mod_id: *env.active_mod_id,
                    ret_pc: (pc + 1) as u32,
                    saved_base: env.saved_words.len() as u32,
                    ret_dst: CALL_FRAME_BEAM_MARKER,
                    saved_count: 0,
                });
                let target_pc = insn.imm_u32();
                if let Some(kc) = kctx.as_deref_mut()
                    && kc.dir.causal_contexts.has_ingress_rules()
                    && let Some(&f) = env.module.find_function_by_entry_pc(target_pc)
                {
                    crate::provenance::maybe_arm_ingress_mfa(
                        kc.gates,
                        env.cold_suspended,
                        kc.dir,
                        env.module.name_atom,
                        f.fun_atom,
                        f.arity,
                        env.self_pid,
                        env.timer_wheel.current_ms.saturating_mul(1_000_000),
                    );
                }
                if crate::trace_ops::breakpoints_armed(env, kctx.as_deref())
                    && let Some(&f) = env.module.find_function_by_entry_pc(target_pc)
                {
                    let depth = env.call_frames.len() as u32;
                    let mfa = (env.module.name_atom, f.fun_atom, f.arity);
                    let hit = crate::trace_ops::on_call_breakpoints(
                        env,
                        kctx.as_deref_mut(),
                        mfa,
                        false,
                        depth,
                        None,
                    );
                    if hit == crate::trace_ops::CallBreak::Reroute {
                        match crate::beam_ops::enter_breakpoint_handler(
                            env,
                            pc,
                            &mut reds,
                            mfa,
                            true,
                            kctx.as_deref_mut(),
                        ) {
                            Ok(Some(next_pc)) => pc = next_pc,
                            Ok(None) => pc += 1,
                            Err(out) => return out,
                        }
                        continue;
                    }
                }
                reds = reds.saturating_sub(1);
                if (target_pc as usize) <= pc
                    && backedge_ready_for_osr(
                        env,
                        kctx.as_deref(),
                        target_pc,
                        reds,
                        allow_osr,
                        boot_suppress,
                        &mut backedge_cache,
                    )
                {
                    *osr_yielded = true;
                    *env.pc = target_pc;
                    *env.reductions_left = reds;
                    return TurnOutcome::YIELD;
                }
                if (target_pc as usize) > pc && !boot_suppress {
                    let _ = env.module.note_warmup_call(target_pc);
                }
                pc = target_pc as usize;
            }
            x if x == Opcode::BCallOnly as u8 => {
                let target_pc = insn.imm_u32();
                if let Some(ring) = env
                    .cold_suspended
                    .as_deref_mut()
                    .and_then(|c| c.shadow_ring.as_deref_mut())
                    && let Some(caller_f) = env.module.function_containing_pc(pc as u32)
                {
                    ring.record_tail_call(
                        env.module.name_atom,
                        caller_f.fun_atom,
                        u16::from(caller_f.arity),
                        *env.active_mod_id,
                        pc as u32,
                    );
                }
                if let Some(kc) = kctx.as_deref_mut() {
                    if kc.dir.causal_contexts.has_ingress_rules()
                        && let Some(&f) = env.module.find_function_by_entry_pc(target_pc)
                    {
                        crate::provenance::maybe_arm_ingress_mfa(
                            kc.gates,
                            env.cold_suspended,
                            kc.dir,
                            env.module.name_atom,
                            f.fun_atom,
                            f.arity,
                            env.self_pid,
                            env.timer_wheel.current_ms.saturating_mul(1_000_000),
                        );
                    }
                    if (*kc.gates & dreamvm_core_actor::gate_bits::STATE_LINEAGE) != 0
                        && let Some(&f) = env.module.find_function_by_entry_pc(target_pc)
                        && let Some(lineage) = env
                            .cold_suspended
                            .as_deref_mut()
                            .and_then(|c| c.state_lineage.as_deref_mut())
                    {
                        crate::provenance::observe_tail_call_lineage(
                            env.heap,
                            env.atoms,
                            env.regs,
                            lineage,
                            env.module.name_atom,
                            f.fun_atom,
                            f.arity,
                            env.timer_wheel.current_ms.saturating_mul(1_000_000),
                        );
                    }
                }
                if crate::trace_ops::breakpoints_armed(env, kctx.as_deref())
                    && let Some(&f) = env.module.find_function_by_entry_pc(target_pc)
                {
                    let depth = env.call_frames.len() as u32;
                    let mfa = (env.module.name_atom, f.fun_atom, f.arity);
                    let hit = crate::trace_ops::on_call_breakpoints(
                        env,
                        kctx.as_deref_mut(),
                        mfa,
                        false,
                        depth,
                        None,
                    );
                    if hit == crate::trace_ops::CallBreak::Reroute {
                        match crate::beam_ops::enter_breakpoint_handler(
                            env,
                            pc,
                            &mut reds,
                            mfa,
                            false,
                            kctx.as_deref_mut(),
                        ) {
                            Ok(Some(next_pc)) => pc = next_pc,
                            Ok(None) => pc += 1,
                            Err(out) => return out,
                        }
                        continue;
                    }
                }
                reds = reds.saturating_sub(1);
                if (target_pc as usize) <= pc
                    && backedge_ready_for_osr(
                        env,
                        kctx.as_deref(),
                        target_pc,
                        reds,
                        allow_osr,
                        boot_suppress,
                        &mut backedge_cache,
                    )
                {
                    *osr_yielded = true;
                    *env.pc = target_pc;
                    *env.reductions_left = reds;
                    return TurnOutcome::YIELD;
                }
                if (target_pc as usize) > pc && !boot_suppress {
                    let _ = env.module.note_warmup_call(target_pc);
                }
                pc = target_pc as usize;
            }
            x if x == Opcode::BCallExt as u8 || x == Opcode::BCallExtOnly as u8 => {
                let is_tail = x == Opcode::BCallExtOnly as u8;
                let ext_idx = insn.imm_u32() as usize;
                let Some(&ext) = env.module.ext_calls.get(ext_idx) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                // Native BIFs (`CoreBifRegistry` + `erlang:*`) always take precedence over `.beam` NIF stubs!
                let is_native_bif = crate::beam_ops::is_ext_call_native_bif(
                    env.module,
                    &ext,
                    env.atoms,
                    env.code_server,
                );
                let sandbox_blocked = env.code_server.is_some_and(|cs| {
                    !cs.is_sandbox_trusted()
                        && env.atoms.is_some_and(|a| {
                            !crate::beam_ops::sandbox_allows_mfa(
                                Some(cs),
                                a,
                                ext.mod_atom,
                                ext.fun_atom,
                                ext.arity,
                            )
                        })
                });
                let has_parked_dirty = env
                    .cold_suspended
                    .as_deref()
                    .is_some_and(|c| c.parked_dirty_snapshot.is_some());
                let is_patched_stub = !is_native_bif
                    && !sandbox_blocked
                    && !env.module.nif_stub_entries.is_empty()
                    && env.module.nif_stub_entries.iter().any(|e| {
                        e.pc as usize == pc && e.fun_atom == ext.fun_atom && e.arity == ext.arity
                    });
                let resolved_target =
                    if is_native_bif || sandbox_blocked || has_parked_dirty || is_patched_stub {
                        None
                    } else if let Some(cs) = env.code_server {
                        let callee_mod = cs.effective_module(ext.mod_atom, ext.fun_atom, ext.arity);
                        let mod_ep = cs.module_epoch_of(callee_mod);
                        let ic = &env.module.export_ics[ext.export_ic_idx as usize];
                        if let Some(hit) = ic.probe(mod_ep) {
                            Some(hit)
                        } else if cs.has_pending_on_load(callee_mod) {
                            match cs.resolve_export_for_caller(
                                env.self_pid,
                                ext.mod_atom,
                                ext.fun_atom,
                                ext.arity,
                            ) {
                                ExportLookup::Resolved { mod_id, entry_pc } => {
                                    Some((mod_id, entry_pc))
                                }
                                ExportLookup::ParkOnLoadPending => {
                                    *env.pc = pc as u32;
                                    *env.reductions_left = 0;
                                    return TurnOutcome {
                                        kind: dreamvm_core_actor::TurnKind::Trap,
                                        payload: dreamvm_core_code::pack_on_load_trap_payload(
                                            callee_mod,
                                        ),
                                    };
                                }
                                ExportLookup::Undef => None,
                            }
                        } else if let Some((target_id, entry_pc)) =
                            cs.resolve_export(ext.mod_atom, ext.fun_atom, ext.arity)
                        {
                            // The cache is fresh while the answering module's epoch holds.
                            ic.populate(mod_ep, target_id, entry_pc);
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
                    let debug_break = kctx.as_deref().is_some_and(|kc| {
                        (*kc.gates & dreamvm_core_actor::gate_bits::DEBUG_BREAK) != 0
                    });
                    // Pick the callee's image before anything records the call, so a
                    // module that is gone leaves the caller where it was.
                    let next_mod = env.code_server.and_then(|cs| {
                        if debug_break {
                            cs.instrumented_ref_for_mod_id(target_mod_id)
                                .or_else(|| cs.get_by_id(target_mod_id))
                        } else if target_mod_id != *env.active_mod_id {
                            cs.get_by_id(target_mod_id)
                        } else {
                            None
                        }
                    });
                    if next_mod.is_none()
                        && target_mod_id != *env.active_mod_id
                        && env.code_server.is_some()
                    {
                        *env.pc = pc as u32;
                        *env.reductions_left = reds;
                        return TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
                    }
                    if !is_tail {
                        env.call_frames.push(CallFrame {
                            caller_mod_id: *env.active_mod_id,
                            ret_pc: (pc + 1) as u32,
                            saved_base: env.saved_words.len() as u32,
                            ret_dst: CALL_FRAME_BEAM_MARKER,
                            saved_count: 0,
                        });
                    } else if let Some(ring) = env
                        .cold_suspended
                        .as_deref_mut()
                        .and_then(|c| c.shadow_ring.as_deref_mut())
                        && let Some(caller_f) = env.module.function_containing_pc(pc as u32)
                    {
                        ring.record_tail_call(
                            env.module.name_atom,
                            caller_f.fun_atom,
                            u16::from(caller_f.arity),
                            *env.active_mod_id,
                            pc as u32,
                        );
                    }
                    if let Some(kc) = kctx.as_deref_mut() {
                        if kc.dir.causal_contexts.has_ingress_rules() {
                            crate::provenance::maybe_arm_ingress_mfa(
                                kc.gates,
                                env.cold_suspended,
                                kc.dir,
                                ext.mod_atom,
                                ext.fun_atom,
                                ext.arity,
                                env.self_pid,
                                env.timer_wheel.current_ms.saturating_mul(1_000_000),
                            );
                        }
                        if is_tail
                            && (*kc.gates & dreamvm_core_actor::gate_bits::STATE_LINEAGE) != 0
                            && let Some(lineage) = env
                                .cold_suspended
                                .as_deref_mut()
                                .and_then(|c| c.state_lineage.as_deref_mut())
                        {
                            crate::provenance::observe_tail_call_lineage(
                                env.heap,
                                env.atoms,
                                env.regs,
                                lineage,
                                ext.mod_atom,
                                ext.fun_atom,
                                ext.arity,
                                env.timer_wheel.current_ms.saturating_mul(1_000_000),
                            );
                        }
                    }
                    if crate::beam_ops::records_calls(env) {
                        crate::beam_ops::save_call(
                            env,
                            dreamvm_core_actor::SavedCall::Export {
                                module: ext.mod_atom,
                                function: ext.fun_atom,
                                arity: ext.arity,
                            },
                        );
                    }
                    if crate::trace_ops::breakpoints_armed(env, kctx.as_deref()) {
                        let depth = env.call_frames.len() as u32;
                        let mfa = (ext.mod_atom, ext.fun_atom, ext.arity);
                        let hit = crate::trace_ops::on_call_breakpoints(
                            env,
                            kctx.as_deref_mut(),
                            mfa,
                            true,
                            depth,
                            None,
                        );
                        if hit == crate::trace_ops::CallBreak::Reroute {
                            match crate::beam_ops::enter_breakpoint_handler(
                                env,
                                pc,
                                &mut reds,
                                mfa,
                                !is_tail,
                                kctx.as_deref_mut(),
                            ) {
                                Ok(Some(next_pc)) => pc = next_pc,
                                Ok(None) => pc += 1,
                                Err(out) => return out,
                            }
                            continue;
                        }
                    }
                    if env.code_server.is_some() {
                        if let Some(next_mod) = next_mod
                            && !core::ptr::eq(env.module, next_mod)
                        {
                            env.enter_module(next_mod);
                        }
                        *env.active_mod_id = target_mod_id;
                    }
                    if !boot_suppress {
                        let _ = env.module.note_warmup_call(entry_pc);
                    }
                    reds = reds.saturating_sub(1);
                    pc = entry_pc as usize;
                } else {
                    let bif_ic = env.module.bif_ics.get(ext.bif_ic_idx as usize);
                    let r = dispatch_mfa_with_ic_kernel(
                        env,
                        pc,
                        &mut reds,
                        ext.mod_atom,
                        ext.fun_atom,
                        ext.arity,
                        is_tail,
                        bif_ic,
                        kctx.as_deref_mut(),
                    );
                    match r {
                        Ok(Some(next_pc)) => {
                            if *env.gc_reductions != 0 {
                                bill_collections(env.gc_reductions, &mut reds, env.cold_suspended);
                            }
                            pc = next_pc;
                        }
                        Ok(None) => {
                            if *env.gc_reductions != 0 {
                                bill_collections(env.gc_reductions, &mut reds, env.cold_suspended);
                            }
                            pc += 1;
                        }
                        Err(out) => return out,
                    }
                }
            }
            x if x == Opcode::BReturn as u8 => {
                let mut ret_val = env.regs[0];
                let cur_depth = env.call_frames.len() as u32;
                if let Some(kc) = kctx.as_deref_mut()
                    && crate::trace_ops::has_pending_return_trace(env, cur_depth)
                {
                    let site = env.call_frames.last().map(|f| (f.caller_mod_id, f.ret_pc));
                    ret_val = crate::trace_ops::on_return_traced(env, kc, cur_depth, ret_val, site);
                    env.regs[0] = ret_val;
                }
                if let Some(frame) = env.call_frames.pop() {
                    if frame.ret_dst != CALL_FRAME_BEAM_MARKER {
                        let base = frame.saved_base as usize;
                        let count = frame.saved_count as usize;
                        let Some(saved) = env.saved_words.get(base..base + count) else {
                            return TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
                        };
                        env.regs[..count].copy_from_slice(saved);
                        env.saved_words.truncate(base);
                        env.regs[(frame.ret_dst as usize) & 0xF] = ret_val;
                    }
                    env.clamp_young_stack_watermark();
                    if frame.caller_mod_id != *env.active_mod_id
                        && let Some(cs) = env.code_server
                    {
                        let debug_break = kctx.as_deref().is_some_and(|kc| {
                            (*kc.gates & dreamvm_core_actor::gate_bits::DEBUG_BREAK) != 0
                        });
                        let caller_mod_opt = if debug_break {
                            cs.instrumented_ref_for_mod_id(frame.caller_mod_id)
                                .or_else(|| cs.get_by_id(frame.caller_mod_id))
                        } else {
                            cs.get_by_id(frame.caller_mod_id)
                        };
                        let Some(caller_mod) = caller_mod_opt else {
                            // The return address belongs to an image this process no longer
                            // has, so it cannot be paired with the callee's.
                            *env.pc = pc as u32;
                            *env.reductions_left = reds;
                            return TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
                        };
                        env.enter_module(caller_mod);
                        *env.active_mod_id = frame.caller_mod_id;
                    }
                    pc = frame.ret_pc as usize;
                } else {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return TurnOutcome::completed(ret_val);
                }
            }
            x if x == Opcode::BIsType as u8 => {
                let Some(kind) = TypeTestKind::from_u8(insn.flags_u8()) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                if eval_type_test(env.heap, kind, val) {
                    pc += 1;
                } else {
                    pc = insn.imm_u32() as usize;
                }
            }
            x if x == Opcode::BIsFunction2 as u8 => {
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let arity_w = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                if eval_is_function2(env.heap, val, arity_w, env.module, env.code_server) {
                    pc += 1;
                } else {
                    pc = insn.target_pc24() as usize;
                }
            }
            x if x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEqExact as u8
                || x == Opcode::BIsNeExact as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8 =>
            {
                let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let pass = if x == Opcode::BIsEqExact as u8 {
                    eq_exact(env.heap, env.atoms, lhs, rhs)
                } else if x == Opcode::BIsNeExact as u8 {
                    !eq_exact(env.heap, env.atoms, lhs, rhs)
                } else if x == Opcode::BIsEq as u8 {
                    eq_arith(env.heap, env.atoms, lhs, rhs)
                } else if x == Opcode::BIsNe as u8 {
                    !eq_arith(env.heap, env.atoms, lhs, rhs)
                } else if x == Opcode::BIsLt as u8 {
                    cmp_terms(env.heap, env.atoms, lhs, rhs) == Ordering::Less
                } else {
                    cmp_terms(env.heap, env.atoms, lhs, rhs) != Ordering::Less
                };
                if pass {
                    pc += 1;
                } else {
                    let target = insn.target_pc24() as usize;
                    if target <= pc {
                        reds = reds.saturating_sub(1);
                        if backedge_ready_for_osr(
                            env,
                            kctx.as_deref(),
                            target as u32,
                            reds,
                            allow_osr,
                            boot_suppress,
                            &mut backedge_cache,
                        ) {
                            *osr_yielded = true;
                            *env.pc = target as u32;
                            *env.reductions_left = reds;
                            return TurnOutcome::YIELD;
                        }
                    }
                    pc = target;
                }
            }
            x if x == Opcode::BTestArity as u8 => {
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let expected = insn.b16() as u32;
                if tuple_arity_of(env.heap, val) == Some(expected) {
                    pc += 1;
                } else {
                    pc = insn.target_pc24() as usize;
                }
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let Some(&desc) = env.module.tagged_tuples.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                if check_tagged_tuple(env.heap, val, desc.arity, desc.tag_atom) {
                    pc += 1;
                } else {
                    pc = desc.fail_pc as usize;
                }
            }
            x if x == Opcode::BSelectVal as u8 => {
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let Some(jt) = env.module.jump_tables.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_JUMP_TABLE);
                };
                let target = crate::beam_ops::resolve_select_val_jump(env, jt, val) as usize;
                if target <= pc {
                    reds = reds.saturating_sub(1);
                    if backedge_ready_for_osr(
                        env,
                        kctx.as_deref(),
                        target as u32,
                        reds,
                        allow_osr,
                        boot_suppress,
                        &mut backedge_cache,
                    ) {
                        *osr_yielded = true;
                        *env.pc = target as u32;
                        *env.reductions_left = reds;
                        return TurnOutcome::YIELD;
                    }
                }
                pc = target;
            }
            x if x == Opcode::BSelectTupleArity as u8 => {
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let Some(jt) = env.module.jump_tables.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_JUMP_TABLE);
                };
                let target = match tuple_arity_of(env.heap, val) {
                    Some(arity) => jt.resolve_tuple_arity(arity) as usize,
                    None => jt.resolve(RawWord::NON_VALUE) as usize,
                };
                if target <= pc {
                    reds = reds.saturating_sub(1);
                    if backedge_ready_for_osr(
                        env,
                        kctx.as_deref(),
                        target as u32,
                        reds,
                        allow_osr,
                        boot_suppress,
                        &mut backedge_cache,
                    ) {
                        *osr_yielded = true;
                        *env.pc = target as u32;
                        *env.reductions_left = reds;
                        return TurnOutcome::YIELD;
                    }
                }
                pc = target;
            }
            x if x == Opcode::BPutList as u8 => {
                let dst = insn.reg_a16();
                let h = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let t = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                let cell = match env.heap.try_alloc_cons(h, t) {
                    Some(w) => w,
                    None => {
                        gc_turn_roots_billed(env, None, 2, &mut reds);
                        if has_isolate_quota_refusal(env) {
                            match handle_isolate_quota_refusal(env, pc, reds) {
                                Ok(next_pc) => {
                                    pc = next_pc;
                                    continue;
                                }
                                Err(out) => return out,
                            }
                        }
                        let h2 = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                        let t2 = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                        alloc_cons_post_gc(env.heap, h2, t2)
                    }
                };
                write_reg16(env.regs, env.saved_words, dst, cell);
                pc += 1;
            }
            x if x == Opcode::BGetList as u8 => {
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let pair = env
                    .heap
                    .with_turn_read(src, |read, bw| {
                        read.as_cons(bw).map(|(h, t)| (h.raw(), t.raw()))
                    })
                    .flatten();
                let Some((h, t)) = pair else {
                    match raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG)) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    }
                    continue;
                };
                write_reg16(env.regs, env.saved_words, insn.reg_b16(), h);
                write_reg16(env.regs, env.saved_words, insn.reg_c16(), t);
                pc += 1;
            }
            x if x == Opcode::BGetHd as u8 => {
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let hd = env
                    .heap
                    .with_turn_read(src, |read, bw| read.as_cons(bw).map(|(h, _)| h.raw()))
                    .flatten();
                let Some(h) = hd else {
                    match raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG)) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    }
                    continue;
                };
                write_reg16(env.regs, env.saved_words, insn.reg_a16(), h);
                pc += 1;
            }
            x if x == Opcode::BGetTl as u8 => {
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let tl = env
                    .heap
                    .with_turn_read(src, |read, bw| read.as_cons(bw).map(|(_, t)| t.raw()))
                    .flatten();
                let Some(t) = tl else {
                    match raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG)) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    }
                    continue;
                };
                write_reg16(env.regs, env.saved_words, insn.reg_a16(), t);
                pc += 1;
            }
            x if x == Opcode::BPutTuple2 as u8 => {
                let dst = insn.reg_a16();
                let a = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let b = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                let tup = match env.heap.try_alloc_tuple2(a, b) {
                    Some(w) => w,
                    None => {
                        gc_turn_roots_billed(env, None, 3, &mut reds);
                        if has_isolate_quota_refusal(env) {
                            match handle_isolate_quota_refusal(env, pc, reds) {
                                Ok(next_pc) => {
                                    pc = next_pc;
                                    continue;
                                }
                                Err(out) => return out,
                            }
                        }
                        let a2 = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                        let b2 = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                        alloc_tuple2_post_gc(env.heap, a2, b2)
                    }
                };
                write_reg16(env.regs, env.saved_words, dst, tup);
                pc += 1;
            }
            x if x == Opcode::BPutTuple as u8 => {
                let dst = insn.reg_a16();
                let Some(desc) = env.module.tuple_builds.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let mut elems: Vec<RawWord> = Vec::with_capacity(desc.elems.len());
                for &op in &*desc.elems {
                    elems.push(read_op16(env.regs, env.saved_words, env.module, op));
                }
                let tup = alloc_tuple_gc(env, &elems);
                if has_isolate_quota_refusal(env) {
                    match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    }
                }
                write_reg16(env.regs, env.saved_words, dst, tup);
                pc += 1;
            }
            x if x == Opcode::BGetTupleElem as u8 => {
                let dst = insn.reg_a16();
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let idx_0based = (usize::from(insn.flags_u8()) << 16) | usize::from(insn.c16());
                let idx_1based = idx_0based + 1;
                let elem = env
                    .heap
                    .with_turn_read(src, |read, bw| {
                        read.tuple_element_1based(bw, idx_1based).map(|e| e.raw())
                    })
                    .flatten();
                let Some(val) = elem else {
                    return TurnOutcome::fault(FAULT_BAD_TUPLE_ELEM);
                };
                write_reg16(env.regs, env.saved_words, dst, val);
                pc += 1;
            }
            x if x == Opcode::BUpdateRecord as u8 => {
                let dst = insn.reg_a16();
                let Some(desc) = env.module.update_records.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let mut elems = match copy_record_source(env, desc) {
                    Ok(elems) => elems,
                    Err(src) => {
                        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src]);
                        match raise_beam_error(env, pc, reds, ATOM_ERROR, reason) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                        continue;
                    }
                };
                if !apply_record_updates(env, desc, &mut elems) {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return TurnOutcome::fault(FAULT_BAD_TUPLE_ELEM);
                }
                let updated = alloc_tuple_gc(env, &elems);
                if has_isolate_quota_refusal(env) {
                    match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    }
                }
                write_reg16(env.regs, env.saved_words, dst, updated);
                pc += 1;
            }
            x if (Opcode::BAdd as u8..=Opcode::BBsr as u8).contains(&x) => {
                let code = match x {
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
                let dst = insn.reg_a16();
                let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                match eval_body_binop(env, code, lhs, rhs) {
                    Ok(res) => {
                        write_reg16(env.regs, env.saved_words, dst, res);
                        pc += 1;
                    }
                    Err(reason_atom) => {
                        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                            *env.pc = pc as u32;
                            *env.reductions_left = 0;
                            return TurnOutcome::YIELD;
                        }
                        // Read again: evaluating may have collected, which moved the operands.
                        let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                        let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                        match raise_arith_op_error(env, pc, reds, code, &[lhs, rhs], reason_atom) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                    }
                }
            }
            x if x == Opcode::BNeg as u8 || x == Opcode::BBnot as u8 => {
                let code = if x == Opcode::BNeg as u8 {
                    Opcode::BNeg
                } else {
                    Opcode::BBnot
                };
                let dst = insn.reg_a16();
                let arg = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                match eval_body_unop(env, code, arg) {
                    Ok(res) => {
                        write_reg16(env.regs, env.saved_words, dst, res);
                        pc += 1;
                    }
                    Err(reason_atom) => {
                        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                            *env.pc = pc as u32;
                            *env.reductions_left = 0;
                            return TurnOutcome::YIELD;
                        }
                        // Read again: evaluating may have collected, which moved the operand.
                        let arg = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                        match raise_arith_op_error(env, pc, reds, code, &[arg], reason_atom) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                    }
                }
            }
            x if x == Opcode::BBifCall as u8 => {
                let Some(&site) = env.module.bif_sites.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                *env.reductions_left = reds;
                let outcome = eval_bif_site_with_kernel(env, pc, &site, kctx.as_deref_mut());
                reds = *env.reductions_left;
                match outcome {
                    BifSiteOutcome::Value(res) => {
                        write_reg16(env.regs, env.saved_words, site.dst, res);
                        pc += 1;
                    }
                    BifSiteOutcome::GuardFailed => pc = site.fail_pc as usize,
                    BifSiteOutcome::Unwound(Ok(next_pc)) => pc = next_pc,
                    BifSiteOutcome::Unwound(Err(out)) => return out,
                }
            }
            x if x == Opcode::BFuncInfo as u8 => match raise_func_info_clause(env, pc, reds) {
                Ok(next_pc) => pc = next_pc,
                Err(out) => return out,
            },
            x if x == Opcode::BIfEnd as u8 => {
                match raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_IF_CLAUSE)) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BTryCaseEnd as u8 =>
            {
                let tag_atom = if x == Opcode::BBadmatch as u8 {
                    ATOM_BADMATCH
                } else if x == Opcode::BCaseEnd as u8 {
                    ATOM_CASE_CLAUSE
                } else if x == Opcode::BBadrecord as u8 {
                    ATOM_BADRECORD
                } else {
                    ATOM_TRY_CLAUSE
                };
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let reason = alloc_tuple_gc(env, &[RawWord::atom(tag_atom), val]);
                match raise_beam_error(env, pc, reds, ATOM_ERROR, reason) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            // --- Closures, Maps, Exceptions, and Floats (`0x73..=0x89`) ---
            x if x == Opcode::BMakeFun3 as u8 => {
                if !exec_make_fun3(env, insn.reg_a16(), insn.imm_u32() as usize) {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                }
                if has_isolate_quota_refusal(env) {
                    match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    }
                }
                pc += 1;
            }
            x if x == Opcode::BCallFun as u8 => {
                let arity = insn.flags_u8();
                let fun_word = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let tail_dealloc = tail_dealloc_after_call_fun(env.module, pc);
                match exec_call_fun_tail_aware(
                    env,
                    pc,
                    &mut reds,
                    arity,
                    fun_word,
                    tail_dealloc,
                    kctx.as_deref_mut(),
                ) {
                    Ok(Some(next_pc)) => pc = next_pc,
                    Ok(None) => pc += 1,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BApply as u8 => {
                let arity = insn.flags_u8();
                let is_tail = insn.a16() != 0;
                let a_idx = arity as usize;
                let m_opt = env.regs.get(a_idx).and_then(|w| w.as_atom());
                let f_opt = env.regs.get(a_idx + 1).and_then(|w| w.as_atom());
                let (Some(m_atom), Some(f_atom)) = (m_opt, f_opt) else {
                    match crate::beam_ops::raise_apply_opcode_badarg(env, pc, reds, a_idx) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    }
                    continue;
                };
                match dispatch_mfa_dynamic_with_kernel(
                    env,
                    pc,
                    &mut reds,
                    m_atom,
                    f_atom,
                    arity,
                    is_tail,
                    kctx.as_deref_mut(),
                ) {
                    Ok(Some(next_pc)) => pc = next_pc,
                    Ok(None) => pc += 1,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BPutMapAssoc as u8 || x == Opcode::BPutMapExact as u8 => {
                let is_exact = x == Opcode::BPutMapExact as u8;
                match exec_put_map(
                    env,
                    pc,
                    reds,
                    is_exact,
                    insn.reg_a16(),
                    insn.imm_u32() as usize,
                ) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BGetMapElements as u8 => {
                let Some(desc) = env.module.map_ops.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                match exec_get_map_elements(env, insn.op_a16(), desc) {
                    Some(usize::MAX) => pc += 1,
                    Some(fail_pc) => pc = fail_pc,
                    None => return TurnOutcome::fault(FAULT_BAD_MAP_GET),
                }
            }
            x if x == Opcode::BHasMapFields as u8 => {
                let Some(desc) = env.module.map_ops.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                let fail_pc = desc.fail_pc as usize;
                if exec_has_map_fields(env, insn.op_a16(), desc) {
                    pc += 1;
                } else {
                    pc = fail_pc;
                }
            }
            x if x == Opcode::BCatch as u8 || x == Opcode::BTry as u8 => {
                let y_idx = insn.a16();
                let handler_pc = insn.imm_u32();
                let kind = if x == Opcode::BCatch as u8 {
                    CatchKind::LegacyCatch
                } else {
                    CatchKind::StructuredTry
                };
                env.catch_frames.push(CatchFrame {
                    kind,
                    mod_id: *env.active_mod_id,
                    handler_pc,
                    call_depth: env.call_frames.len() as u32,
                    y_stack_depth: env.saved_words.len() as u32,
                });
                write_reg16(env.regs, env.saved_words, Reg16::y(y_idx), RawWord::nil());
                pc += 1;
            }
            x if x == Opcode::BCatchEnd as u8 => {
                exec_catch_end(env, insn.a16());
                pc += 1;
            }
            x if x == Opcode::BTryEnd as u8 => {
                let _ = env.catch_frames.pop();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(insn.a16()),
                    RawWord::nil(),
                );
                pc += 1;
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
                pc += 1;
            }
            x if x == Opcode::BRaise as u8 => {
                let trace = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let reason = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let class_atom = extract_trace_class(env.heap, trace)
                    .or_else(|| {
                        env.regs[0]
                            .as_atom()
                            .filter(|&a| matches!(a, ATOM_ERROR | ATOM_THROW | ATOM_EXIT))
                    })
                    .unwrap_or(ATOM_ERROR);
                match raise_or_unwind(env, pc, reds, class_atom, reason, Some(trace)) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BRawRaise as u8 => {
                let class_w = env.regs[0];
                let reason = env.regs[1];
                let stack = env.regs[2];
                let valid_class = class_w
                    .as_atom()
                    .filter(|&a| matches!(a, ATOM_ERROR | ATOM_THROW | ATOM_EXIT));
                if let Some(class_atom) = valid_class
                    && (extract_trace_class(env.heap, stack).is_some()
                        || eval_type_test(env.heap, TypeTestKind::List, stack))
                {
                    match raise_or_unwind(env, pc, reds, class_atom, reason, Some(stack)) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    }
                } else {
                    env.regs[0] = RawWord::atom(ATOM_BADARG);
                    pc += 1;
                }
            }
            x if x == Opcode::BBuildStacktrace as u8 => {
                env.regs[0] = build_stacktrace(env, env.regs[0]);
                pc += 1;
            }
            x if x == Opcode::BFconv as u8 => {
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                match read_num_as_f64(env.heap, src) {
                    Some(v) => {
                        env.fregs[dst_fr] = v;
                        pc += 1;
                    }
                    None => match raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    ) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    },
                }
            }
            x if x == Opcode::BFload as u8 => {
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                match read_exact_f64(env.heap, src) {
                    Some(v) => {
                        env.fregs[dst_fr] = v;
                        pc += 1;
                    }
                    None => match raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    ) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    },
                }
            }
            x if x == Opcode::BFstore as u8 => {
                let dst = insn.reg_a16();
                let src_fr = (insn.b16() as usize) & (NUM_F_REGS - 1);
                let boxed = alloc_float_gc(env, env.fregs[src_fr]);
                if has_isolate_quota_refusal(env) {
                    match handle_isolate_quota_refusal(env, pc, reds) {
                        Ok(next_pc) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(out) => return out,
                    }
                }
                write_reg16(env.regs, env.saved_words, dst, boxed);
                pc += 1;
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                let dst_fr = (insn.flags_u8() as usize) & (NUM_F_REGS - 1);
                let packed = insn.a16();
                let fa = env.fregs[((packed >> 8) as usize) & (NUM_F_REGS - 1)];
                let fb = env.fregs[(packed as usize) & (NUM_F_REGS - 1)];
                let res = if x == Opcode::BFadd as u8 {
                    fa + fb
                } else if x == Opcode::BFsub as u8 {
                    fa - fb
                } else if x == Opcode::BFmul as u8 {
                    fa * fb
                } else if fb == 0.0 {
                    f64::NAN
                } else {
                    fa / fb
                };
                if res.is_finite() {
                    env.fregs[dst_fr] = res;
                    pc += 1;
                } else {
                    let fail_pc = insn.imm_u32();
                    if fail_pc != NO_FAIL_PC {
                        pc = fail_pc as usize;
                    } else {
                        match raise_beam_error(
                            env,
                            pc,
                            reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARITH),
                        ) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                    }
                }
            }
            x if x == Opcode::BFnegate as u8 => {
                let dst_fr = (insn.flags_u8() as usize) & (NUM_F_REGS - 1);
                let src_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                env.fregs[dst_fr] = -env.fregs[src_fr];
                pc += 1;
            }
            x if x == Opcode::BBeamSend as u8 => {
                let dst_pid = env.regs[0];
                let msg = env.regs[1];
                if let Some(cs) = env.code_server
                    && !cs.is_sandbox_trusted()
                {
                    let send_blocked = !cs.sandbox_surface().allows_send()
                        || dreamvm_core_bif::CoreBifRegistry::resolve_by_names("erlang", "send", 2)
                            .is_some_and(|s| !cs.is_bif_slot_allowed(s))
                        || env.atoms.is_some_and(|a| {
                            !cs.is_mfa_surface_allowed(
                                a,
                                dreamvm_core_word::ATOM_ERLANG,
                                a.intern("send"),
                                2,
                            )
                        });
                    if send_blocked {
                        let send = env.atoms.map_or(0, |a| a.intern("send"));
                        if let Some(atoms) = env.atoms {
                            crate::beam_ops::notify_sandbox_mfa_denied(
                                atoms,
                                dreamvm_core_word::ATOM_ERLANG,
                                send,
                                2,
                            );
                        }
                        match crate::beam_ops::raise_bif_error_frames(
                            env,
                            pc,
                            reds,
                            RawWord::atom(dreamvm_core_word::ATOM_UNDEF),
                            (dreamvm_core_word::ATOM_ERLANG, send),
                            &[dst_pid, msg],
                            None,
                            None,
                            false,
                        ) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                        continue;
                    }
                }
                match emit_beam_send(env, kctx.as_deref_mut(), dst_pid, msg) {
                    Ok(copy_reductions) => {
                        // A collecting send trace inside the send may have
                        // relocated the message: the collector rewrote the
                        // register window, so the result reads reg1, not the
                        // pre-call local copy.
                        env.regs[0] = env.regs[1];
                        reds = reds.saturating_sub(copy_reductions).saturating_sub(1);
                        if crate::beam_ops::records_calls(env) {
                            crate::beam_ops::save_call(env, dreamvm_core_actor::SavedCall::Send);
                        }
                        pc += 1;
                    }
                    Err(ERR_PORT_BUSY_PARK) => return park_on_busy_port(env, pc, reds),
                    Err(atom_err) => {
                        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                            *env.pc = pc as u32;
                            *env.reductions_left = 0;
                            return TurnOutcome::YIELD;
                        }
                        // The `send` instruction fails as the `erlang:send/2` BIF does: its
                        // frame, with both arguments, tops the stacktrace.
                        let send = env.atoms.map_or(0, |a| a.intern("send"));
                        match crate::beam_ops::raise_bif_error_with_info(
                            env,
                            pc,
                            reds,
                            RawWord::atom(atom_err),
                            dreamvm_core_word::ATOM_ERLANG,
                            send,
                            &[dst_pid, msg],
                            Some("erl_erts_errors"),
                            None,
                        ) {
                            Ok(next_pc) => pc = next_pc,
                            Err(out) => return out,
                        }
                    }
                }
            }
            x if x == Opcode::BLoopRec as u8 => {
                let mut peeked = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor);
                if peeked.is_none()
                    && let Some(kc) = kctx.as_deref_mut()
                {
                    if let Some(reason) = flush_self_turn_signals(env, kc, true) {
                        kc.terminate_self = Some(reason);
                        *env.pc = pc as u32;
                        *env.reductions_left = reds;
                        return TurnOutcome::fault(dreamvm_core_code::FAULT_UNCAUGHT_EXCEPTION);
                    }
                    peeked = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor);
                }
                if peeked.is_none()
                    && crate::beam_ops::has_unreceived_signals(kctx.as_deref(), env.self_pid)
                {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return TurnOutcome::YIELD;
                }
                if let Some(msg) = peeked {
                    write_reg16(env.regs, env.saved_words, insn.reg_a16(), msg);
                    pc += 1;
                } else {
                    pc = insn.imm_u32() as usize;
                }
            }
            x if x == Opcode::BLoopRecEnd as u8 => {
                *env.save_cursor = env.save_cursor.saturating_add(1);
                reds = reds.saturating_sub(1);
                let target = insn.imm_u32();
                if backedge_ready_for_osr(
                    env,
                    kctx.as_deref(),
                    target,
                    reds,
                    allow_osr,
                    boot_suppress,
                    &mut backedge_cache,
                ) {
                    *osr_yielded = true;
                    *env.pc = target;
                    *env.reductions_left = reds;
                    return TurnOutcome::YIELD;
                }
                pc = target as usize;
            }
            x if x == Opcode::BRemoveMessage as u8 => {
                crate::trace_ops::exec_remove_message_traced(env, kctx.as_deref_mut(), &mut reds);
                pc += 1;
            }
            x if x == Opcode::BWait as u8 => {
                *env.pc = insn.imm_u32();
                *env.reductions_left = reds;
                return TurnOutcome::WAITING_RECV;
            }
            x if x == Opcode::BWaitTimeout as u8 => {
                if insn.imm_u32() != pc as u32
                    && env
                        .mailbox
                        .peek_at_cursor(*env.msg_head, env.save_cursor)
                        .is_some()
                {
                    pc = insn.imm_u32() as usize;
                    continue;
                }
                let t_val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                if t_val == RawWord::atom(ATOM_INFINITY) {
                    *env.pc = insn.imm_u32();
                    *env.reductions_left = reds;
                    return TurnOutcome::WAITING_RECV;
                }
                let tv_err = env.atoms.map_or(ATOM_BADARG, |a| a.intern("timeout_value"));
                let Some(ms) = t_val
                    .as_small()
                    .filter(|&n| (0..=u32::MAX as i64).contains(&n))
                else {
                    match raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(tv_err)) {
                        Ok(next_pc) => pc = next_pc,
                        Err(out) => return out,
                    }
                    continue;
                };
                if ms == 0 {
                    pc += 1;
                } else {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    let tok = env.timer_wheel.schedule(ms as u64, env.self_pid.0);
                    return TurnOutcome::waiting_timer(tok.0);
                }
            }
            x if x == Opcode::BTimeout as u8 => {
                *env.save_cursor = 0;
                crate::beam_ops::save_call(env, dreamvm_core_actor::SavedCall::Timeout);
                pc += 1;
            }
            x if x == Opcode::BDebugLine as u8 => {
                // `i_enabled_line_breakpoint` (`instrs.tab`): an armed line saves
                // its live X registers in a Y frame and calls
                // `erts_internal:breakpoint(M, F, A, Line)` (the next insn);
                // otherwise both are skipped. The breakpoint function itself
                // is never stopped in (`erts_line_breakpoint_hit__prepare_call`).
                let live = insn.a16() as usize;
                let hit = env
                    .module
                    .debug_line_at(pc as u32)
                    .filter(|&line| {
                        env.code_server
                            .is_some_and(|cs| cs.line_breakpoint_armed(env.module.name_atom, line))
                    })
                    .and_then(|line| {
                        let f = env.module.function_containing_pc(pc as u32)?;
                        let atoms = env.atoms?;
                        let in_handler = atoms.resolve(env.module.name_atom).as_deref()
                            == Some("erts_internal")
                            && atoms.resolve(f.fun_atom).as_deref() == Some("breakpoint")
                            && f.arity == 4;
                        (!in_handler).then_some((f.fun_atom, f.arity, line))
                    });
                if let Some((fun_atom, arity, line)) = hit
                    && live <= env.regs.len()
                {
                    for i in (0..live).rev() {
                        let x = env.regs[i];
                        env.saved_words.push(x);
                    }
                    env.regs[0] = RawWord::atom(env.module.name_atom);
                    env.regs[1] = RawWord::atom(fun_atom);
                    env.regs[2] = RawWord::small(i64::from(arity));
                    env.regs[3] = RawWord::small(i64::from(line));
                    pc += 1;
                } else {
                    pc += 3;
                }
            }
            x if x == Opcode::BDebugLineRestore as u8 => {
                // `i_line_breakpoint_cleanup`: Y(i) holds X(i).
                let live = insn.a16() as usize;
                let top = env.saved_words.len();
                if live > top || live > env.regs.len() {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                }
                for i in 0..live {
                    env.regs[i] = env.saved_words[top - 1 - i];
                }
                env.saved_words.truncate(top - live);
                pc += 1;
            }
            x if x == Opcode::BNop as u8 => {
                if insn.flags_u8() == 1 {
                    match crate::beam_ops::eval_nif_start_with_kernel(
                        env,
                        pc,
                        &mut reds,
                        insn.a16() as usize,
                        insn.imm_u32() as usize,
                        kctx.as_deref_mut(),
                    ) {
                        Ok(Some(next_pc)) => pc = next_pc,
                        Ok(None) => pc += 1,
                        Err(out) => return out,
                    }
                } else {
                    pc += 1;
                }
            }
            x if x == Opcode::BCoverageFunc as u8 => {
                if let Some(cov) = env.module.coverage.as_deref()
                    && let Some(slot) = cov.func_counters.get(insn.imm_u32() as usize)
                {
                    if insn.flags_u8() != 0 {
                        slot.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    } else {
                        slot.store(1, core::sync::atomic::Ordering::Relaxed);
                    }
                }
                pc += 1;
            }
            x if x == Opcode::BExecutableLine as u8 => {
                if let Some(cov) = env.module.coverage.as_deref()
                    && let Some(slot) = cov.line_counters.get(insn.imm_u32() as usize)
                {
                    if insn.flags_u8() != 0 {
                        slot.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    } else {
                        slot.store(1, core::sync::atomic::Ordering::Relaxed);
                    }
                }
                pc += 1;
            }
            x if x == Opcode::BBsStartMatch4 as u8 => {
                match exec_beam_bs_start_match(
                    env,
                    pc,
                    insn.reg_a16(),
                    insn.op_b16(),
                    insn.target_pc24(),
                ) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BBsGetPos as u8 => {
                if !exec_beam_bs_get_pos(env, insn.reg_a16(), insn.op_b16()) {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                }
                pc += 1;
            }
            x if x == Opcode::BBsSetPos as u8 => {
                if !exec_beam_bs_set_pos(env, insn.op_b16(), insn.op_c16()) {
                    *env.pc = pc as u32;
                    return TurnOutcome::fault(FAULT_BAD_BS_MATCH);
                }
                pc += 1;
            }
            x if x == Opcode::BBsGetU8 as u8
                || x == Opcode::BBsGetU16Be as u8
                || x == Opcode::BBsGetU32Be as u8 =>
            {
                let width = if x == Opcode::BBsGetU8 as u8 {
                    8
                } else if x == Opcode::BBsGetU16Be as u8 {
                    16
                } else {
                    32
                };
                pc = exec_beam_bs_get_fast_int(
                    env,
                    pc,
                    insn.reg_a16(),
                    insn.op_b16(),
                    width,
                    insn.target_pc24(),
                );
            }
            x if x == Opcode::BBsTestTail as u8 => {
                match exec_beam_bs_test_tail(env, pc, insn.imm_u32() as usize) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BBsGetBinary as u8 => {
                match exec_beam_bs_get_binary(env, pc, reds, insn.imm_u32() as usize) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BBsGeneral as u8 => {
                match exec_beam_bs_general(env, pc, reds, insn.imm_u32() as usize) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BBsCreateBin as u8 => {
                match exec_beam_bs_create_bin(env, pc, &mut reds, insn.imm_u32() as usize) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BBsInitWritable as u8 => match exec_beam_bs_init_writable(env, pc) {
                Ok(next_pc) => pc = next_pc,
                Err(out) => return out,
            },
            x if x == Opcode::BRecvMarker as u8 => {
                exec_recv_marker(env, insn);
                pc += 1;
            }
            x if x == Opcode::BNativeRecord as u8 => {
                match exec_native_record(env, pc, reds, insn.imm_u32() as usize) {
                    Ok(next_pc) => pc = next_pc,
                    Err(out) => return out,
                }
            }
            x if x == Opcode::BUnimplemented as u8 => {
                *env.pc = pc as u32;
                *env.reductions_left = reds;
                return TurnOutcome::fault(FAULT_UNIMPLEMENTED_BEAM_OP);
            }
            _ => {
                *env.pc = pc as u32;
                return TurnOutcome::fault(FAULT_BAD_INSN);
            }
        }
    }
}

/// OTP 29 Fibonacci heap size table (`erts_next_heap_size`: `233, 376, 610, 987, 1598, 2586, ...`).
#[inline]
pub fn next_otp_heap_size(needed: usize) -> usize {
    if needed <= 233 {
        return 233;
    }
    let mut prev = 142usize;
    let mut cur = 233usize;
    while cur < needed {
        let Some(next) = prev.checked_add(cur).and_then(|s| s.checked_add(1)) else {
            return needed;
        };
        prev = cur;
        cur = next;
    }
    cur
}

/// Whether a collection refused to pass this process's `max_heap_size` with `kill`
/// set, so the process dies `killed`.
#[inline]
pub fn exceeds_max_heap_kill(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.max_heap_reached.is_some())
}

/// Whether the most recent GC or stack expansion exceeded the active isolate's
/// `IsolateMemoryQuota` after a shrinking full sweep.
#[inline]
pub fn has_isolate_quota_refusal(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.isolate_quota_refused)
}

#[cold]
pub fn take_isolate_quota_refusal(env: &mut InterpTurnEnv<'_, '_>) -> bool {
    if let Some(cold) = env.cold_suspended.as_deref_mut()
        && cold.isolate_quota_refused
    {
        cold.isolate_quota_refused = false;
        return true;
    }
    false
}

#[cold]
pub fn handle_isolate_quota_refusal(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Result<usize, TurnOutcome> {
    let _ = take_isolate_quota_refusal(env);
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return Err(TurnOutcome::YIELD);
    }
    let sys_lim = crate::beam_ops::system_limit_atom(env);
    let (res, _, _) = dreamvm_core_heap::quota::with_provisional_quota_check(|| {
        crate::beam_ops::raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(sys_lim))
    });
    if let Ok(handler_pc) = res {
        let cost = gc_turn_roots_impl(env, None, 0, true, true, true, GcCaller::Code);
        add_gc_reductions(env.gc_reductions, cost);
        let _ = take_isolate_quota_refusal(env);
        Ok(handler_pc)
    } else {
        res
    }
}

/// Makes room for `stack_need` more saved words, admitting exactly the bytes the stack's
/// allocation grows by. A refusal by the isolate quota is left on the process for
/// [`handle_isolate_quota_refusal`], and the stack is not grown.
///
/// The new capacity follows the standard vector's amortized growth, but is chosen here so
/// that the admission and the allocation that follows ask for the same extent.
#[inline]
pub fn reserve_stack_words(env: &mut InterpTurnEnv<'_, '_>, stack_need: usize) {
    let (len, cap) = (env.saved_words.len(), env.saved_words.capacity());
    if len.checked_add(stack_need).is_some_and(|n| n <= cap) {
        return;
    }
    grow_stack_words(env, stack_need);
}

#[cold]
#[inline(never)]
fn grow_stack_words(env: &mut InterpTurnEnv<'_, '_>, stack_need: usize) {
    /// The first allocation of a `Vec<RawWord>` is four words, whatever the need.
    const MIN_STACK_CAPACITY_WORDS: usize = 4;
    let (len, cap) = (env.saved_words.len(), env.saved_words.capacity());
    let Some(needed) = len.checked_add(stack_need) else {
        return;
    };
    let new_cap = needed
        .max(cap.saturating_mul(2))
        .max(MIN_STACK_CAPACITY_WORDS);
    if dreamvm_core_heap::quota::has_active_isolate_quota() {
        let extra_bytes = (new_cap - cap).saturating_mul(core::mem::size_of::<RawWord>());
        let admitted = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            acct.check_total_bytes(extra_bytes)
        })
        .unwrap_or(true);
        if !admitted {
            crate::beam_ops::ensure_cold_state(env.cold_suspended).isolate_quota_refused = true;
            return;
        }
    }
    env.saved_words.reserve_exact(new_cap - len);
}

/// Copies the source tuple of a `BUpdateRecord`. The compiler proves the source is a tuple
/// of the declared size and the validator rejects code that disagrees, so any other value
/// is the `Err` payload for `{badrecord, Src}`.
pub fn copy_record_source(
    env: &InterpTurnEnv<'_, '_>,
    desc: &UpdateRecordDesc,
) -> Result<Vec<RawWord>, RawWord> {
    let src = read_op16(env.regs, env.saved_words, env.module, desc.src);
    env.heap
        .with_turn_read(src, |read, _| {
            let s = read.space_slice(src.0);
            let idx = src.ptr_index();
            let hdr = s.get(idx)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE
                || RawWord::header_payload(hdr) != desc.size as usize
            {
                return None;
            }
            Some(s.get(idx + 1..idx + 1 + desc.size as usize)?.to_vec())
        })
        .flatten()
        .ok_or(src)
}

/// Applies a `BUpdateRecord`'s updates to the copied tuple `elems`. `false` when an update
/// names a field the source tuple does not have: the loader checked the offsets against the
/// declared record size, and the compiler proved the source has that size, so a shorter
/// tuple means the code is not what was loaded. The tuple is not published then.
pub fn apply_record_updates(
    env: &InterpTurnEnv<'_, '_>,
    desc: &UpdateRecordDesc,
    elems: &mut [RawWord],
) -> bool {
    for &(offset_1based, val_op) in &*desc.updates {
        let Some(slot) = (offset_1based as usize)
            .checked_sub(1)
            .and_then(|pos0| elems.get_mut(pos0))
        else {
            return false;
        };
        *slot = read_op16(env.regs, env.saved_words, env.module, val_op);
    }
    true
}

/// Who asked for a collection, which decides the stack it sees.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GcCaller {
    /// The running code: a heap test or a BIF. OTP's x86-64 JIT runs these on
    /// the process's native stack after a call into shared code, so the stack
    /// it collects with holds that call's return address too
    /// (`emit_garbage_collect` and `emit_enter_runtime`, beam/jit/x86).
    Code,
    /// Another process's request or a literal-area release, which a process
    /// handles while it is not running (`erts_proc_sys_task`, erl_process.c).
    Signal,
}

#[inline]
fn backedge_ready_for_osr(
    env: &InterpTurnEnv<'_, '_>,
    kctx: Option<&KernelTurnCtx<'_>>,
    target_pc: u32,
    reds: u32,
    allow_osr: bool,
    boot_suppress: bool,
    backedge_cache: &mut (u32, u32, u32, usize),
) -> bool {
    if boot_suppress {
        return false;
    }
    let rx_or_claim_ready = if env
        .module
        .module_rx_entry(core::sync::atomic::Ordering::Relaxed)
        != 0
    {
        true
    } else if env.module.uses_whole_module_jit() {
        env.module.note_backedge_for_slot(0)
    } else {
        let cur_mod_id = *env.active_mod_id;
        let slot_idx = if backedge_cache.0 == cur_mod_id
            && target_pc >= backedge_cache.1
            && target_pc < backedge_cache.2
        {
            Some(backedge_cache.3)
        } else if let Some(idx) = env.module.func_slot_index_containing_pc(target_pc) {
            if let Some((s, e)) = env.module.function_pc_range(idx) {
                *backedge_cache = (cur_mod_id, s as u32, e as u32, idx);
            }
            Some(idx)
        } else {
            None
        };
        slot_idx.is_some_and(|idx| env.module.note_backedge_for_slot(idx))
    };
    allow_osr
        && rx_or_claim_ready
        && reds > 0
        && env.module.debug_line_sites.is_empty()
        && !crate::trace_ops::breakpoints_armed(env, kctx)
        && kctx.is_none_or(|kc| (*kc.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) == 0)
}

#[inline]
fn gc_turn_roots_billed(
    env: &mut InterpTurnEnv<'_, '_>,
    overflow: Option<&OverflowScratch>,
    min_free_after: usize,
    reds: &mut u32,
) {
    gc_turn_roots(env, overflow, min_free_after);
    if *env.gc_reductions != 0 {
        bill_collections(env.gc_reductions, reds, env.cold_suspended);
    }
}

/// A collection the running code needs to allocate `min_free_after` words.
/// Its cost waits in [`InterpTurnEnv::gc_reductions`] for [`bill_collections`].
#[inline(never)]
#[cold]
pub fn gc_turn_roots(
    env: &mut InterpTurnEnv<'_, '_>,
    overflow: Option<&OverflowScratch>,
    min_free_after: usize,
) {
    let cost = gc_turn_roots_impl(
        env,
        overflow,
        min_free_after,
        false,
        false,
        true,
        GcCaller::Code,
    );
    add_gc_reductions(env.gc_reductions, cost);
}

/// A full sweep the running code asked for, or hibernation's when
/// `shrink_to_live` is set; billed as [`gc_turn_roots`] is.
#[inline(never)]
#[cold]
pub fn gc_turn_roots_full(
    env: &mut InterpTurnEnv<'_, '_>,
    min_free_after: usize,
    shrink_to_live: bool,
) {
    let cost = gc_turn_roots_impl(
        env,
        None,
        min_free_after,
        true,
        shrink_to_live,
        !shrink_to_live,
        GcCaller::Code,
    );
    add_gc_reductions(env.gc_reductions, cost);
}

/// A collection another process requested with `garbage_collect/1,2`, full
/// when `major` is set. The scheduler bills it to the process's next slice,
/// as OTP's system task does (`scheduler_gc_proc`, erl_process.c).
#[inline(never)]
#[cold]
pub fn gc_on_request(env: &mut InterpTurnEnv<'_, '_>, major: bool) {
    let cost = gc_turn_roots_impl(env, None, 0, major, false, true, GcCaller::Signal);
    add_gc_reductions(env.gc_reductions, cost);
}

/// The collection OTP runs when it schedules in a process whose heap fragments
/// or binaries call for one (`ERTS_IS_GC_DESIRED` in `erts_schedule`,
/// erl_process.c), billed to the slice about to start.
#[cold]
pub fn gc_on_schedule_in(env: &mut InterpTurnEnv<'_, '_>) {
    let cost = gc_turn_roots_impl(env, None, 0, false, false, true, GcCaller::Signal);
    add_gc_reductions(env.gc_reductions, cost);
}

fn add_gc_reductions(gc_reductions: &mut u32, cost: u32) {
    *gc_reductions = gc_reductions.saturating_add(cost);
}

/// Takes what the process's collections cost (`gc_reductions`, see
/// [`dreamvm_core_actor::ActorColdExec::gc_reductions`])
/// from `reds`, the running slice's remaining reductions, as OTP's
/// `erts_garbage_collect_nobump` and `BUMP_REDS` take them from `fcalls`: at
/// most what is left. A collection that takes all of it leaves OTP's `fcalls`
/// at zero, and the process runs on to its next call, whose reduction takes
/// `fcalls` below zero before it yields. A call here yields when it takes
/// `reds` to zero, so one reduction is left for that call and billed as
/// overdraft.
#[cold]
pub fn bill_collections(
    gc_reductions: &mut u32,
    reds: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
) {
    let cost = core::mem::take(gc_reductions);
    if *reds == 0 {
        return;
    }
    if cost < *reds {
        *reds -= cost;
    } else {
        *reds = 1;
        let cold = crate::beam_ops::ensure_cold_state(cold);
        cold.reductions_overdraft = cold.reductions_overdraft.saturating_add(1);
    }
}

/// Runs a collection and returns what it cost the process (`gc_cost`), or zero when it
/// did not run (a delayed collection or one `max_heap_size` refused).
fn gc_turn_roots_impl(
    env: &mut InterpTurnEnv<'_, '_>,
    overflow: Option<&OverflowScratch>,
    min_free_after: usize,
    full_gc: bool,
    shrink_to_live: bool,
    emit_monitor: bool,
    _caller: GcCaller,
) -> u32 {
    cold_path();
    if overflow.is_none()
        && env
            .cold_suspended
            .as_ref()
            .is_some_and(|cold| cold.gc_delayed)
    {
        if dreamvm_core_heap::quota::has_active_isolate_quota()
            && !dreamvm_core_heap::quota::is_in_provisional_quota_check()
        {
            let need_bytes = min_free_after.saturating_mul(8);
            let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                acct.check_total_bytes(need_bytes)
            })
            .unwrap_or(true);
            if !ok {
                crate::beam_ops::ensure_cold_state(env.cold_suspended).isolate_quota_refused = true;
            }
        }
        env.heap.grow_young(min_free_after);
        return 0;
    }
    if let Some(cold) = env.cold_suspended.as_mut() {
        cold.collect_when_scheduled = false;
    }
    let monitor = dreamvm_core_actor::system_monitor::gc_watch();
    // Hibernation-style shrinking is not reported; quota recovery and quota-pressure GCs are.
    let monitored = emit_monitor && monitor != GcWatch::default();
    let mut shrink_to_live = shrink_to_live;
    let mut quota_pressure = false;
    if dreamvm_core_heap::quota::has_active_isolate_quota() {
        quota_pressure = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            let max_tot = acct.quota().max_total_bytes;
            let max_bin = acct.quota().max_binary_bytes;
            let need_bytes = min_free_after.saturating_mul(8);
            acct.total_live_bytes().saturating_add(need_bytes) > max_tot
                || acct.binary_live_bytes() > (max_bin / 4).saturating_mul(3)
        })
        .unwrap_or(false);
        if quota_pressure {
            shrink_to_live = true;
        }
    }
    let gc_since = (monitored && monitor.long_gc != 0).then(std::time::Instant::now);
    let full_requested =
        full_gc || quota_pressure || env.heap.minor_gc_count as usize >= fullsweep_after(env);
    let usage = env.heap.young_top + overflow.map_or(0, |ov| ov.words.len());
    let stack_words = env.stack_words();
    let min_heap = process_min_heap_size(env).max(64);
    let gc_tracers = crate::trace_ops::gc_tracers(env);
    let words_before = usage + env.heap.old_top;
    let bin_vheap_before = env.heap.bin_vheap_young;
    let max_heap = env
        .cold_suspended
        .as_ref()
        .map_or(MaxHeapSize::DEFAULT, |cold| cold.max_heap);
    let check_max_heap = max_heap.size != 0 && !shrink_to_live;

    let mut minor_fallback = false;
    if !full_requested {
        if !gc_tracers.is_empty() {
            crate::trace_ops::record_gc_trace(
                env,
                stack_words,
                &gc_tracers,
                "gc_minor_start",
                min_free_after,
            );
        }
        let max_budget_exceeded = check_max_heap
            && !env.heap.old.is_empty()
            && (usage + min_free_after + env.heap.old.len() + stack_words) as u64 > max_heap.size;
        minor_fallback =
            max_budget_exceeded || !old_generation_takes_mature(env.heap, usage, max_heap.size);
        if minor_fallback && !gc_tracers.is_empty() {
            crate::trace_ops::record_gc_trace(env, stack_words, &gc_tracers, "gc_minor_end", 0);
        }
    }
    let full_gc = full_requested || minor_fallback;
    let full_block =
        (full_gc && !shrink_to_live).then(|| full_sweep_young_words(env.heap, usage, min_heap));
    if full_gc && !gc_tracers.is_empty() {
        crate::trace_ops::record_gc_trace(
            env,
            stack_words,
            &gc_tracers,
            "gc_major_start",
            min_free_after,
        );
    }
    let end_tag = if full_gc {
        "gc_major_end"
    } else {
        "gc_minor_end"
    };

    let msacc_since = dreamvm_core_actor::kernel::msacc_turn::armed().then(std::time::Instant::now);
    let old_top_before = env.heap.old_top;
    let window = env.x_window.min(MAX_X_REGS);
    let saved_len = env.saved_words.len();
    let minor_watermark = if full_gc {
        0
    } else {
        let frame_base = env
            .call_frames
            .last()
            .map_or(0, |f| f.saved_base as usize)
            .min(saved_len);
        (*env.young_stack_watermark).min(frame_base)
    };
    #[cfg(debug_assertions)]
    for (slot_idx, &w) in env.saved_words[..minor_watermark].iter().enumerate() {
        debug_assert!(
            !(w.is_direct_ptr() && w.ptr_space() == SPACE_YOUNG),
            "young_stack_watermark ({minor_watermark}) skipped live SPACE_YOUNG pointer {:#x} at saved_words[{slot_idx}]",
            w.0
        );
    }

    // Zero-allocation in-place root scanning (`0` `Global` `Vec<RawWord>` allocations on the
    // common path!). Only if a rare cross-language activation stack is active do we pull its root
    // list.
    let mut caller_frame_roots: Vec<RawWord> = Vec::new();
    if let Some(cold) = env.cold_suspended.as_deref_mut() {
        for frame in &mut cold.caller_frames {
            dreamvm_core_actor::push_parked_activation_roots(frame, &mut caller_frame_roots);
        }
    }

    {
        let regs = &mut env.regs[..window];
        let stack_slice = &mut env.saved_words[minor_watermark..];
        let mailbox = &mut *env.mailbox;
        let outbox = &mut *env.outbox;
        let msg_head = *env.msg_head;
        let cold_suspended = &mut *env.cold_suspended;
        let caller_frame_slice = &mut caller_frame_roots[..];

        let visit = |relocate: &mut dyn FnMut(&mut RawWord)| {
            for r in regs.iter_mut() {
                relocate(r);
            }
            for r in stack_slice.iter_mut() {
                relocate(r);
            }
            mailbox.visit_live_roots_mut(msg_head, relocate);
            // A pending cooperative send is not yet delivered: its payload is live
            // in this heap and the driver reads it from here after the turn.
            for msg in outbox.iter_mut() {
                relocate(&mut msg.payload);
            }
            if let Some(cold) = cold_suspended.as_deref_mut() {
                if let Some(tok) = cold.seq_token.as_mut() {
                    relocate(&mut tok.label);
                    relocate(&mut tok.sender);
                }
                if let Some(parked) = cold.parked_bif.as_mut() {
                    parked.visit_roots(relocate);
                }
            }
            for r in caller_frame_slice.iter_mut() {
                relocate(r);
            }
        };

        let prev_young_len = env.heap.young.len();
        if full_gc && shrink_to_live {
            env.heap.collect_hibernate_visit(overflow, visit);
            env.ic_table.fill(0);
        } else if let Some(young_words) = full_block {
            env.heap
                .collect_full_visit(overflow, young_words, false, visit);
            env.ic_table.fill(0);
        } else {
            let young_words = prev_young_len.max(min_heap);
            env.heap.collect_minor_visit(overflow, young_words, visit);
        }
        if !shrink_to_live && prev_young_len < min_heap {
            // Expanding an initial sub-`min_heap_size` lazy nursery (`32 -> 233` words)
            // must not prematurely mark brand-new survivors as mature for `Old` tenuring
            // before the process has completed one full `min_heap_size` nursery cycle.
            env.heap.young_mature_limit = 0;
        }
    }

    if !caller_frame_roots.is_empty()
        && let Some(cold) = env.cold_suspended.as_deref_mut()
    {
        let mut cur = 0usize;
        for frame in &mut cold.caller_frames {
            dreamvm_core_actor::write_back_parked_activation_roots(
                frame,
                &caller_frame_roots,
                &mut cur,
            );
        }
        debug_assert_eq!(cur, caller_frame_roots.len());
    }

    // Update `young_stack_watermark`:
    // - After Full GC, `Old -> Young` evacuation may place `SPACE_YOUNG` pointers anywhere in
    //   `saved_words`, so reset to `0`.
    // - After Minor GC, advance past any prefix strictly below the current frame base that
    //   contains zero `SPACE_YOUNG` pointers (immediates, `SPACE_OLD`, `SPACE_LITERAL`).
    if full_gc {
        *env.young_stack_watermark = 0;
    } else {
        let frame_base = env
            .call_frames
            .last()
            .map_or(0, |f| f.saved_base as usize)
            .min(env.saved_words.len());
        let mut wm = minor_watermark.min(frame_base);
        while wm < frame_base {
            let w = env.saved_words[wm];
            if w.is_direct_ptr() && w.ptr_space() == SPACE_YOUNG {
                break;
            }
            wm += 1;
        }
        *env.young_stack_watermark = wm;
    }

    // Size binary virtual heaps from surviving bytes.
    let min_vheap = process_min_bin_vheap_bytes(env);
    let heap = &mut *env.heap;
    if full_gc {
        heap.bin_old_vheap_limit =
            next_vheap_size(bin_vheap_before, heap.bin_old_vheap_limit, min_vheap);
    }
    heap.bin_vheap_limit = next_vheap_size(heap.bin_vheap_young, heap.bin_vheap_limit, min_vheap);
    heap.needs_gc = heap.bin_vheap_young > heap.bin_vheap_limit;

    let live_after = if full_gc {
        env.heap.young_top + env.heap.old_top
    } else {
        env.heap.young_top + (env.heap.old_top - old_top_before)
    };
    // Every outcome reports to the tracers, msacc, the monitor and the code server's
    // statistics below, so the quota branches leave this block with their cost, not the
    // function.
    let cost = 'cost: {
        if shrink_to_live {
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let ov_cap_bytes = overflow.map_or(0, |ov| ov.words.capacity().saturating_mul(8));
                let extra_needed_words = env
                    .heap
                    .young_top
                    .saturating_add(min_free_after)
                    .saturating_sub(env.heap.young.len());
                let extra_needed_bytes = extra_needed_words.saturating_mul(8);
                let mut headroom_words = min_free_after;
                let refused = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    let post_drop_live = acct.total_live_bytes().saturating_sub(ov_cap_bytes);
                    let max_tot = acct.quota().max_total_bytes;
                    if post_drop_live.saturating_add(extra_needed_bytes) > max_tot {
                        acct.record_total_bytes_refusal(extra_needed_bytes, post_drop_live);
                        true
                    } else {
                        headroom_words = max_tot.saturating_sub(post_drop_live) / 8;
                        false
                    }
                })
                .unwrap_or(false);
                if refused {
                    if !dreamvm_core_heap::quota::is_in_provisional_quota_check() {
                        crate::beam_ops::ensure_cold_state(env.cold_suspended)
                            .isolate_quota_refused = true;
                    }
                    if min_free_after > 0
                        && env.heap.young_top.saturating_add(min_free_after) > env.heap.young.len()
                    {
                        env.heap.young.resize(
                            env.heap.young_top.saturating_add(min_free_after),
                            RawWord(0),
                        );
                    }
                    break 'cost dreamvm_core_heap::gc_cost(live_after, 0);
                }
                if quota_pressure {
                    let min_needed = env.heap.young_top.saturating_add(min_free_after);
                    let desired = env
                        .heap
                        .young_top
                        .saturating_add(min_free_after.max(env.heap.young_top / 2).max(min_heap));
                    let max_len = env.heap.young.len().saturating_add(headroom_words);
                    let target = desired.min(max_len).max(min_needed);
                    if target > env.heap.young.len() {
                        env.heap.young.resize(target, RawWord(0));
                    }
                    break 'cost dreamvm_core_heap::gc_cost(live_after, 0);
                }
            }
            if min_free_after > 0 && env.heap.young_top + min_free_after > env.heap.young.len() {
                let needed = env.heap.young_top.saturating_add(min_free_after);
                env.heap.young.resize(needed, RawWord(0));
            }
            dreamvm_core_heap::gc_cost(live_after, 0)
        } else {
            // Generational nursery headroom (`P7`): keep `young` scaled to
            // `max(young_top + min_free_after, (young_top + old_top / 4) * 3)` so promoting
            // mature data to `Old` never collapses `young` back to `64`/`233` words on `gc_churn`.
            let required = (env.heap.young_top + min_free_after).max(min_heap);
            let ov_words = overflow.map_or(0, |ov| ov.words.len());
            let desired = if full_gc {
                required.max(env.heap.young_top.saturating_mul(2))
            } else {
                let floor = if !check_max_heap && !monitored && env.code_server.is_some() {
                    if ov_words > 0 && env.heap.minor_gc_count >= 32 {
                        (env.heap.young_top + ov_words)
                            .saturating_mul(8)
                            .clamp(512, 262_144)
                    } else if env.heap.minor_gc_count >= 16 {
                        512
                    } else {
                        0
                    }
                } else {
                    0
                };
                required.max(floor).max(
                    env.heap
                        .young_top
                        .saturating_add(env.heap.old_top / 4)
                        .saturating_mul(3),
                )
            };
            let cur_len = env.heap.young.len();
            if check_max_heap {
                let budget = (max_heap.size as usize)
                    .saturating_sub(env.heap.old.len().saturating_add(stack_words));
                let target = desired
                    .next_power_of_two()
                    .max(desired)
                    .min(budget)
                    .max(required);
                if target != cur_len {
                    env.heap.resize_young(target, target < cur_len);
                }
            } else if desired > cur_len {
                let mut grown = desired.next_power_of_two().max(desired);
                if dreamvm_core_heap::quota::has_active_isolate_quota() {
                    let max_words = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        let headroom_bytes = acct
                            .quota()
                            .max_total_bytes
                            .saturating_sub(acct.total_live_bytes());
                        cur_len.saturating_add(headroom_bytes / 8)
                    })
                    .unwrap_or(grown);
                    grown = grown.min(max_words).max(required);
                }
                env.heap.resize_young(grown, false);
            } else if env.heap.young_top < cur_len / 8
                && cur_len > desired.saturating_mul(2)
                && cur_len > min_heap.max(512)
            {
                let shrunk = desired.max(min_heap).max(512);
                if shrunk < cur_len {
                    env.heap.resize_young(shrunk, true);
                }
            }
            dreamvm_core_heap::gc_cost(live_after, 0)
        }
    };
    if check_max_heap {
        let reached = MaxHeapReached {
            total_words: env.heap.young.len() + env.heap.old.len() + stack_words,
            new_heap_words: 0,
            new_old_heap_words: 0,
        };
        let _ = refuse_at_max_heap(
            env,
            stack_words,
            &gc_tracers,
            max_heap,
            reached,
            min_free_after,
        );
    }
    if let Some(since) = msacc_since {
        dreamvm_core_actor::kernel::msacc_turn::record_gc(since.elapsed());
    }
    let reclaimed = words_before.saturating_sub(env.heap.young_top + env.heap.old_top);
    if let Some(cs) = env.code_server {
        cs.record_garbage_collection(reclaimed as u64);
    }
    if !gc_tracers.is_empty() {
        crate::trace_ops::record_gc_trace(env, stack_words, &gc_tracers, end_tag, reclaimed);
    }
    if monitored {
        record_monitored_gc(env, stack_words, monitor, gc_since);
    }
    cost
}

#[cold]
fn record_monitored_gc(
    env: &InterpTurnEnv<'_, '_>,
    stack_words: usize,
    monitor: GcWatch,
    since: Option<std::time::Instant>,
) {
    use dreamvm_core_actor::system_monitor::{GcEvent, record_gc};
    let long_gc = since.and_then(|since| {
        if monitor.test_sleep != 0 {
            std::thread::sleep(std::time::Duration::from_millis(monitor.test_sleep));
        }
        let ms = u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX);
        (ms != 0 && ms > monitor.long_gc).then_some(ms)
    });
    let heap = &*env.heap;
    let blocks = (heap.young.len() + heap.old.len()) as u64;
    let large_heap = (monitor.large_heap != 0 && blocks >= monitor.large_heap).then_some(blocks);
    if long_gc.is_none() && large_heap.is_none() {
        return;
    }
    let [old_block, block, mbuf, _recent, stack, old, young, ..] =
        crate::emulator_log::gc_info_values(heap, stack_words).map(|v| v as u64);
    record_gc(GcEvent {
        pid: env.self_pid,
        long_gc,
        large_heap,
        sizes: [old_block, block, mbuf, stack, old, young],
    });
}

/// A BEAM process's collection roots in one vector, used by literal-area release helpers.
pub(crate) struct GcRoots {
    pub(crate) words: Vec<RawWord>,
    window: usize,
    mb_start: usize,
    mb_end: usize,
    meta_start: usize,
    meta_end: usize,
    cold_start: usize,
    seq_label_slot: Option<usize>,
    parked_slot: Option<usize>,
}

impl GcRoots {
    pub(crate) fn gather(env: &mut InterpTurnEnv<'_, '_>) -> Self {
        let window = env.x_window.min(MAX_X_REGS);
        let mut words = Vec::with_capacity(window + env.saved_words.len() + 16);
        words.extend_from_slice(&env.regs[..window]);
        words.extend_from_slice(env.saved_words);
        let mb_start = words.len();
        env.mailbox.push_live_roots(*env.msg_head, &mut words);
        let mb_end = words.len();

        let meta_start = words.len();
        env.heap.push_meta_roots(&mut words);
        let meta_end = words.len();

        let cold_start = words.len();
        let mut seq_label_slot: Option<usize> = None;
        let mut parked_slot: Option<usize> = None;
        if let Some(cold) = env.cold_suspended.as_deref_mut() {
            for frame in &mut cold.caller_frames {
                dreamvm_core_actor::push_parked_activation_roots(frame, &mut words);
            }
            if let Some(tok) = cold.seq_token.as_ref() {
                seq_label_slot = Some(words.len());
                words.push(tok.label);
                words.push(tok.sender);
            }
            if let Some(parked) = cold.parked_bif.as_mut() {
                parked_slot = Some(words.len());
                parked.visit_roots(&mut |word| words.push(*word));
            }
        }
        Self {
            words,
            window,
            mb_start,
            mb_end,
            meta_start,
            meta_end,
            cold_start,
            seq_label_slot,
            parked_slot,
        }
    }

    pub(crate) fn mailbox_mut(&mut self) -> &mut [RawWord] {
        &mut self.words[self.mb_start..self.mb_end]
    }

    pub(crate) fn scatter(&self, env: &mut InterpTurnEnv<'_, '_>) {
        let roots = &self.words;
        let window = self.window;
        env.regs[..window].copy_from_slice(&roots[..window]);
        env.saved_words
            .copy_from_slice(&roots[window..self.mb_start]);
        env.mailbox
            .write_back_live_roots(*env.msg_head, &roots[self.mb_start..self.mb_end]);
        env.heap
            .write_back_meta_roots(&roots[self.meta_start..self.meta_end]);
        if let Some(cold) = env.cold_suspended.as_deref_mut() {
            let mut cur = self.cold_start;
            for frame in &mut cold.caller_frames {
                dreamvm_core_actor::write_back_parked_activation_roots(frame, roots, &mut cur);
            }
            if let (Some(slot_idx), Some(tok)) = (self.seq_label_slot, cold.seq_token.as_mut()) {
                tok.label = roots[slot_idx];
                tok.sender = roots[slot_idx + 1];
            }
            if let (Some(at), Some(parked)) = (self.parked_slot, cold.parked_bif.as_mut()) {
                parked.write_back_roots(&roots[at..]);
            }
        }
    }
}

/// Runs a full sweep then copies references to `area` onto `old`.
pub fn gc_copy_literal_area(
    env: &mut InterpTurnEnv<'_, '_>,
    area: &ActiveLiteralArea,
) -> Option<u32> {
    let sweep_cost = gc_turn_roots_impl(env, None, 0, true, false, true, GcCaller::Signal);
    if env
        .cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.max_heap_reached.is_some())
    {
        return None;
    }
    let old_block_words = area.len().max(64);
    if let Some(cold) = env.cold_suspended.as_ref()
        && cold.max_heap.size != 0
        && cold.max_heap.kill
    {
        let mut total = env.heap.young.len().saturating_add(old_block_words);
        if cold.max_heap.include_shared_binaries {
            let bin_bytes = env
                .heap
                .bin_vheap_old
                .saturating_add(env.heap.bin_vheap_young)
                .saturating_add(env.heap.cold.backing_bytes());
            total = total.saturating_add(bin_bytes / core::mem::size_of::<RawWord>());
        }
        if total as u64 > cold.max_heap.size {
            return None;
        }
    }
    let mut roots = GcRoots::gather(env);
    env.heap
        .copy_literal_area(&mut roots.words, area, old_block_words);
    roots.scatter(env);
    env.ic_table.fill(0);
    let copy_cost = dreamvm_core_heap::gc_cost(env.heap.young_top + area.len(), 0);
    Some(sweep_cost.saturating_add(copy_cost))
}

fn refuse_at_max_heap(
    env: &mut InterpTurnEnv<'_, '_>,
    stack_words: usize,
    gc_tracers: &[(u32, RawWord)],
    setting: MaxHeapSize,
    reached: MaxHeapReached,
    need: usize,
) -> bool {
    let mut used = reached.total_words;
    if setting.include_shared_binaries {
        let bin_bytes =
            env.heap.bin_vheap_old + env.heap.bin_vheap_young + env.heap.cold.backing_bytes();
        used += bin_bytes / core::mem::size_of::<RawWord>();
    }
    if used as u64 <= setting.size {
        return false;
    }
    if !gc_tracers.is_empty() {
        let mut info = crate::emulator_log::gc_info_values(env.heap, stack_words);
        info[0] += reached.new_old_heap_words;
        info[1] += reached.new_heap_words;
        crate::trace_ops::record_gc_trace_info(env, gc_tracers, "gc_max_heap_size", 0, info);
    }
    if !setting.kill {
        return false;
    }
    crate::beam_ops::ensure_cold_state(env.cold_suspended).max_heap_reached = Some(reached);
    env.heap.grow_young(need);
    true
}

/// Whether a minor collection can promote mature data into `old`; allocates an initial `old`
/// slab when mature data exists and `old` is empty.
fn old_generation_takes_mature(
    heap: &mut RegionOwner,
    young_usage: usize,
    max_heap_size: u64,
) -> bool {
    let mature = heap.young_mature_limit;
    if mature == 0 {
        return true;
    }
    if heap.old.is_empty() || heap.old.is_borrowed() {
        if max_heap_size > 0 {
            let init_old = heap
                .old_top
                .saturating_add(mature.saturating_mul(2).max(128));
            if init_old.saturating_add(young_usage) as u64 > max_heap_size {
                return false;
            }
            heap.old.promote_and_resize(heap.old_top, init_old);
        } else {
            let extra = young_usage.saturating_mul(2).max(256).next_power_of_two();
            let init_old = heap.old_top.saturating_add(extra);
            heap.old.promote_and_resize(heap.old_top, init_old);
        }
    }
    !heap.old.is_empty()
        && mature <= heap.old.len().saturating_sub(heap.old_top)
        && heap.bin_old_vheap_limit > heap.bin_vheap_old
}

fn full_sweep_young_words(heap: &RegionOwner, young_usage: usize, min_heap: usize) -> usize {
    young_usage
        .saturating_add(heap.old_top)
        .max(min_heap)
        .max(64)
}

/// This process's `min_bin_vheap_size`, in bytes.
fn process_min_bin_vheap_bytes(env: &InterpTurnEnv<'_, '_>) -> usize {
    let words = env.cold_suspended.as_ref().map_or_else(
        || crate::beam_ops::system_min_bin_vheap_size(env.code_server),
        |cold| cold.min_bin_vheap_size as usize,
    );
    words * core::mem::size_of::<RawWord>()
}

/// This process's `min_heap_size`, or the system's when it never set one.
fn process_min_heap_size(env: &InterpTurnEnv<'_, '_>) -> usize {
    env.cold_suspended.as_ref().map_or_else(
        || crate::beam_ops::system_min_heap_size(env),
        |cold| cold.min_heap_size as usize,
    )
}

/// This process's `fullsweep_after` setting.
pub(crate) fn fullsweep_after(env: &InterpTurnEnv<'_, '_>) -> usize {
    env.cold_suspended
        .as_ref()
        .and_then(|c| c.fullsweep_after)
        .map(|n| n as usize)
        .or_else(|| {
            env.code_server.map(|cs| {
                cs.fullsweep_after
                    .load(core::sync::atomic::Ordering::Acquire)
            })
        })
        .unwrap_or(65_535)
}

fn alloc_cons_post_gc(heap: &mut RegionOwner, head: RawWord, tail: RawWord) -> RawWord {
    let top = heap.young_top;
    heap.young[top] = head;
    heap.young[top + 1] = tail;
    heap.young_top = top + 2;
    RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
}

fn alloc_tuple2_post_gc(heap: &mut RegionOwner, a: RawWord, b: RawWord) -> RawWord {
    let top = heap.young_top;
    heap.young[top] = RawWord::tuple_header(2);
    heap.young[top + 1] = a;
    heap.young[top + 2] = b;
    heap.young_top = top + 3;
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
}

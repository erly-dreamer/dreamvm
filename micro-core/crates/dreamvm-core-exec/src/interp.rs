//! Single-loop 64-bit `Insn(u64)` bytecode interpreter returning a 16-byte `ScalarPair`
//! `TurnOutcome` directly in `(rax, rdx)` (`0` `sret` spills), executing both synthetic
//! micro-core streams and lowered OTP 29 `.beam` modules (`SPACE_LITERAL`, `ExportIC`,
//! `MapKeyIC`, `BifIC`, `SelectVal`, `UpdateRecord`, and selective receive).

use core::cmp::Ordering;
use core::hint::cold_path;

use dreamvm_core_actor::{LocalTimerWheel, MailboxQueue, OutboundMsg, TurnOutcome};
use dreamvm_core_bif::{
    Bif1Id, Bif2Id, Bif3Id, BifErr, RegionOwnerBifExt, bif_binary_part, bif_bs_get_binary_bytes,
    bif_bs_get_u8, bif_bs_get_u16_be, bif_bs_get_u32_be, bif_bs_start_match, bif_bs_test_tail,
    bif_byte_size, bif_element, bif_hd, bif_map_get, bif_map_put, bif_tl, bif_update_map_exact,
};
use dreamvm_core_code::{
    BifSiteDesc, CALL_FRAME_BEAM_MARKER, CallFrame, CatchFrame, CodeModule, CodeServer,
    FAULT_BAD_ARITH, FAULT_BAD_BS_MATCH, FAULT_BAD_CALL_FRAME, FAULT_BAD_INSN,
    FAULT_BAD_JUMP_TABLE, FAULT_BAD_LITERAL, FAULT_BAD_MAP_GET, FAULT_BAD_PC, FAULT_BAD_TUPLE_ELEM,
    FAULT_UNIMPLEMENTED_BEAM_OP, Insn, NO_FAIL_PC, NUM_X_REGS, Op16, Opcode, Reg16, TypeTestKind,
    WAIT_FOREVER_MS,
};
use dreamvm_core_heap::flatmap::map_get_atom;
use dreamvm_core_heap::{OriginAlloc, OverflowScratch, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADMATCH, ATOM_BADRECORD, ATOM_CASE_CLAUSE, ATOM_ERROR, ATOM_FUNCTION_CLAUSE,
    ATOM_IF_CLAUSE, ATOM_INFINITY, ATOM_TRY_CLAUSE, ATOM_UNDEF, AtomTable, HDR_SUBTAG_MASK,
    HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};

use crate::beam_ops::{
    alloc_tuple_gc, check_tagged_tuple, cmp_terms, eq_arith, eq_exact, eval_bif_site,
    eval_body_binop, eval_body_unop, eval_is_function2, eval_type_test, raise_beam_error,
    read_op16, read_reg16, tuple_arity_of, write_reg16,
};

/// Mutable state view passed into `run_turn`.
pub struct InterpTurnEnv<'a, 'code> {
    pub self_pid: RawWord,
    pub regs: &'a mut [RawWord; NUM_X_REGS],
    pub pc: &'a mut u32,
    pub reductions_left: &'a mut u32,
    pub msg_head: &'a mut u32,
    pub save_cursor: &'a mut u32,
    pub heap: &'a mut RegionOwner,
    pub mailbox: &'a mut MailboxQueue,
    pub call_frames: &'a mut Vec<CallFrame, OriginAlloc<Processes>>,
    pub catch_frames: &'a mut Vec<CatchFrame, OriginAlloc<Processes>>,
    pub saved_words: &'a mut Vec<RawWord, OriginAlloc<Processes>>,
    pub ic_table: &'a mut [u32],
    pub module: &'code CodeModule,
    pub active_mod_id: &'a mut u32,
    pub code_server: Option<&'code CodeServer>,
    pub atoms: Option<&'code AtomTable>,
    pub timer_wheel: &'a mut LocalTimerWheel,
    pub outbox: &'a mut Vec<OutboundMsg>,
}

/// Fast single-instruction step probe used to verify `(rax, rdx)` `TurnOutcome` return
/// with zero `sret` spills and zero `panic_bounds_check` calls.
#[inline(always)]
pub fn step_fast_insn(
    regs: &mut [RawWord; NUM_X_REGS],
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
    let mut pc = *env.pc as usize;
    let mut reds = *env.reductions_left;

    loop {
        if reds == 0 {
            *env.pc = pc as u32;
            *env.reductions_left = 0;
            return TurnOutcome::YIELD;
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
                let target = jt.resolve(val) as usize;
                if target <= pc {
                    reds = reds.saturating_sub(1);
                }
                pc = target;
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
                reds = reds.saturating_sub(1);
                pc = insn.imm_u32() as usize;
            }
            x if x == Opcode::Return as u8 => {
                let ret_val = env.regs[insn.a()];
                if let Some(frame) = env.call_frames.pop() {
                    let base = frame.saved_base as usize;
                    let count = (frame.saved_count as usize).min(NUM_X_REGS);
                    let Some(saved) = env.saved_words.get(base..base + count) else {
                        return TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
                    };
                    env.regs[..count].copy_from_slice(saved);
                    env.saved_words.truncate(base);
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
                        gc_turn_roots(env, None, 2);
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
                        gc_turn_roots(env, None, 3);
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                        Bif2Id::MapGet => bif_map_get(ctx, a0, a1),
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                        Bif3Id::MapPut => bif_map_put(ctx, a0, a1, a2),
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                env.outbox.push(OutboundMsg {
                    from_pid: env.self_pid,
                    target_pid: dst_pid,
                    payload: msg,
                });
                reds = reds.saturating_sub(1);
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                            gc_turn_roots(env, Some(&ov), 0);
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
                            gc_turn_roots(env, Some(&ov), 0);
                        }
                        pc += 1;
                    }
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
                if stack_need > 0 {
                    let new_len = env.saved_words.len() + stack_need;
                    env.saved_words.resize(new_len, RawWord::nil());
                }
                if heap_need > 0 && env.heap.young_top + heap_need > env.heap.young.len() {
                    gc_turn_roots(env, None, heap_need);
                }
                pc += 1;
            }
            x if x == Opcode::BDeallocate as u8 || x == Opcode::BTrim as u8 => {
                let drop_words = insn.a16() as usize;
                let new_len = env.saved_words.len().saturating_sub(drop_words);
                env.saved_words.truncate(new_len);
                pc += 1;
            }
            x if x == Opcode::BTestHeap as u8 => {
                let heap_need = insn.a16() as usize;
                if heap_need > 0 && env.heap.young_top + heap_need > env.heap.young.len() {
                    gc_turn_roots(env, None, heap_need);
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
                reds = reds.saturating_sub(1);
                pc = insn.imm_u32() as usize;
            }
            x if x == Opcode::BCallOnly as u8 => {
                reds = reds.saturating_sub(1);
                pc = insn.imm_u32() as usize;
            }
            x if x == Opcode::BCallExt as u8 || x == Opcode::BCallExtOnly as u8 => {
                let is_tail = x == Opcode::BCallExtOnly as u8;
                let ext_idx = insn.imm_u32() as usize;
                let Some(&ext) = env.module.ext_calls.get(ext_idx) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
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
                    reds = reds.saturating_sub(1);
                    pc = entry_pc as usize;
                } else {
                    // Fallback to built-in `erlang:*` BIF call with `X[0..arity]` -> `X[0]`.
                    let synth_site = BifSiteDesc {
                        mod_atom: ext.mod_atom,
                        fun_atom: ext.fun_atom,
                        arity: ext.arity,
                        live: ext.arity,
                        dst: Reg16::x(0),
                        fail_pc: NO_FAIL_PC,
                        args: [Op16::x_reg(0), Op16::x_reg(1), Op16::x_reg(2)],
                        bif_ic_idx: ext.bif_ic_idx,
                    };
                    reds = reds.saturating_sub(1);
                    match eval_bif_site(env, &synth_site) {
                        Ok(val) => {
                            env.regs[0] = val;
                            if is_tail {
                                if let Some(frame) = env.call_frames.pop() {
                                    if frame.caller_mod_id != *env.active_mod_id
                                        && let Some(cs) = env.code_server
                                        && let Some(caller_mod) = cs.get_by_id(frame.caller_mod_id)
                                    {
                                        env.module = caller_mod;
                                        *env.active_mod_id = frame.caller_mod_id;
                                    }
                                    pc = frame.ret_pc as usize;
                                } else {
                                    *env.pc = pc as u32;
                                    *env.reductions_left = reds;
                                    return TurnOutcome::completed(val);
                                }
                            } else {
                                pc += 1;
                            }
                        }
                        Err(reason_atom) => {
                            let reason = if reason_atom == ATOM_BADARG {
                                // Check whether `M:F/A` was actually an undefined external function!
                                let is_erlang =
                                    env.atoms.and_then(|t| t.resolve(ext.mod_atom)).as_deref()
                                        == Some("erlang");
                                if !is_erlang {
                                    RawWord::atom(ATOM_UNDEF)
                                } else {
                                    RawWord::atom(reason_atom)
                                }
                            } else {
                                RawWord::atom(reason_atom)
                            };
                            return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
                        }
                    }
                }
            }
            x if x == Opcode::BReturn as u8 => {
                let ret_val = env.regs[0];
                if let Some(frame) = env.call_frames.pop() {
                    if frame.ret_dst != CALL_FRAME_BEAM_MARKER {
                        let base = frame.saved_base as usize;
                        let count = (frame.saved_count as usize).min(NUM_X_REGS);
                        let Some(saved) = env.saved_words.get(base..base + count) else {
                            return TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
                        };
                        env.regs[..count].copy_from_slice(saved);
                        env.saved_words.truncate(base);
                        env.regs[(frame.ret_dst as usize) & 0xF] = ret_val;
                    }
                    if frame.caller_mod_id != *env.active_mod_id
                        && let Some(cs) = env.code_server
                        && let Some(caller_mod) = cs.get_by_id(frame.caller_mod_id)
                    {
                        env.module = caller_mod;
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
                    eq_exact(env.heap, lhs, rhs)
                } else if x == Opcode::BIsNeExact as u8 {
                    !eq_exact(env.heap, lhs, rhs)
                } else if x == Opcode::BIsEq as u8 {
                    eq_arith(env.heap, lhs, rhs)
                } else if x == Opcode::BIsNe as u8 {
                    !eq_arith(env.heap, lhs, rhs)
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
                let target = jt.resolve(val) as usize;
                if target <= pc {
                    reds = reds.saturating_sub(1);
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
                        gc_turn_roots(env, None, 2);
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
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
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
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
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
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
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
                        gc_turn_roots(env, None, 3);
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
                write_reg16(env.regs, env.saved_words, dst, tup);
                pc += 1;
            }
            x if x == Opcode::BGetTupleElem as u8 => {
                let dst = insn.reg_a16();
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let idx_1based = (insn.c16() as usize) + 1;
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
                        return raise_beam_error(
                            env,
                            pc,
                            reds,
                            ATOM_ERROR,
                            RawWord::atom(reason_atom),
                        );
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
                        return raise_beam_error(
                            env,
                            pc,
                            reds,
                            ATOM_ERROR,
                            RawWord::atom(reason_atom),
                        );
                    }
                }
            }
            x if x == Opcode::BBifCall as u8 => {
                let Some(&site) = env.module.bif_sites.get(insn.imm_u32() as usize) else {
                    return TurnOutcome::fault(FAULT_BAD_INSN);
                };
                match eval_bif_site(env, &site) {
                    Ok(res) => {
                        write_reg16(env.regs, env.saved_words, site.dst, res);
                        pc += 1;
                    }
                    Err(reason_atom) => {
                        if site.fail_pc != NO_FAIL_PC {
                            pc = site.fail_pc as usize;
                        } else {
                            return raise_beam_error(
                                env,
                                pc,
                                reds,
                                ATOM_ERROR,
                                RawWord::atom(reason_atom),
                            );
                        }
                    }
                }
            }
            x if x == Opcode::BFuncInfo as u8 => {
                return raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_FUNCTION_CLAUSE),
                );
            }
            x if x == Opcode::BIfEnd as u8 => {
                return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_IF_CLAUSE));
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
                return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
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
                reds = reds.saturating_sub(1);
                pc += 1;
            }
            x if x == Opcode::BLoopRec as u8 => {
                if let Some(msg) = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor) {
                    write_reg16(env.regs, env.saved_words, insn.reg_a16(), msg);
                    pc += 1;
                } else {
                    pc = insn.imm_u32() as usize;
                }
            }
            x if x == Opcode::BLoopRecEnd as u8 => {
                *env.save_cursor = env.save_cursor.saturating_add(1);
                reds = reds.saturating_sub(1);
                pc = insn.imm_u32() as usize;
            }
            x if x == Opcode::BRemoveMessage as u8 => {
                env.mailbox.remove_at_cursor(env.msg_head, env.save_cursor);
                pc += 1;
            }
            x if x == Opcode::BWait as u8 => {
                *env.pc = insn.imm_u32();
                *env.reductions_left = reds;
                return TurnOutcome::WAITING_RECV;
            }
            x if x == Opcode::BWaitTimeout as u8 => {
                let t_val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                if t_val == RawWord::atom(ATOM_INFINITY) {
                    *env.pc = insn.imm_u32();
                    *env.reductions_left = reds;
                    return TurnOutcome::WAITING_RECV;
                }
                let Some(ms) = t_val.as_small() else {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(dreamvm_core_word::ATOM_BADARG),
                    );
                };
                if ms < 0 {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(dreamvm_core_word::ATOM_BADARG),
                    );
                }
                if ms == 0 {
                    pc += 1;
                } else {
                    *env.pc = insn.imm_u32();
                    *env.reductions_left = reds;
                    let tok = env.timer_wheel.schedule(ms as u64, env.self_pid.0);
                    return TurnOutcome::waiting_timer(tok.0);
                }
            }
            x if x == Opcode::BTimeout as u8 => {
                *env.save_cursor = 0;
                pc += 1;
            }
            x if x == Opcode::BNop as u8 => {
                pc += 1;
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

#[inline(never)]
#[cold]
pub fn gc_turn_roots(
    env: &mut InterpTurnEnv<'_, '_>,
    overflow: Option<&OverflowScratch>,
    min_free_after: usize,
) {
    cold_path();
    let mut roots = Vec::with_capacity(NUM_X_REGS + env.saved_words.len() + 16);
    roots.extend_from_slice(env.regs);
    roots.extend_from_slice(env.saved_words);
    let mb_start = roots.len();
    env.mailbox.push_live_roots(*env.msg_head, &mut roots);

    env.heap.collect_minor(&mut roots, overflow);

    env.regs.copy_from_slice(&roots[..NUM_X_REGS]);
    env.saved_words
        .copy_from_slice(&roots[NUM_X_REGS..mb_start]);
    env.mailbox
        .write_back_live_roots(*env.msg_head, &roots[mb_start..]);

    let needed = env.heap.young_top + min_free_after;
    if needed > env.heap.young.len() {
        let next_cap = (env.heap.young.len().saturating_mul(2)).max(needed).max(32);
        env.heap.young.resize(next_cap, RawWord(0));
    }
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

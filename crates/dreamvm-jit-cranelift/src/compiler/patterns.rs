//! Recognisers for static-append, list-filter, and fused-loop shapes admitted by the lowerer.

use super::*;

/// True iff this is the narrow static BIF call shape the JIT can lower directly.
pub(super) fn is_static_append_call_ext(module: &DreamModule, instr: &Instruction) -> bool {
    let Instruction::CallExt { arity, dest } = instr else {
        return false;
    };
    *arity == 2
        && dest.arity == 2
        && dest.bif_ref().is_some()
        && module
            .atom(dest.module)
            .is_some_and(|atom| atom.as_str() == "erlang")
        && module
            .atom(dest.function)
            .is_some_and(|atom| atom.as_str() == "++")
}

/// True for a `call_ext` / `call_ext_only` to `erlang:error/1` or
/// `erlang:nif_error/1` -- a never-returning single-shot call-out (W3b). The
/// call can ONLY raise, so it is admitted and lowered as an unconditional jump
/// to `deopt_block`: the interpreter re-runs the faulting op (leaf: from the
/// entry args; recursion: from the unwind resume-ip) and raises the exact OTP
/// exception. The call terminates its block -- nothing after it is reachable
/// (like `raise`). This unlocks the large class of compiler-generated
/// list-comprehension / `fun` helpers whose sole cross-module call is the cold
/// `erlang:error(bad_generator)`-style error tail. A user cannot shadow the
/// `erlang` builtins, so module+function+arity uniquely identifies the pair.
pub(super) fn is_never_returning_error_call(module: &DreamModule, instr: &Instruction) -> bool {
    let dest = match instr {
        Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => dest,
        _ => return false,
    };
    dest.arity == 1
        && module
            .atom(dest.module)
            .is_some_and(|atom| atom.as_str() == "erlang")
        && module
            .atom(dest.function)
            .is_some_and(|atom| matches!(atom.as_str(), "error" | "nif_error"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StaticAppendNilRhsWindow {
    pub(super) src_x: usize,
    pub(super) cacheable: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StaticAppendNilRhsFrameWindow {
    pub(super) append_src_x: usize,
    pub(super) end: usize,
}

pub(super) fn static_append_nil_rhs_window(
    module: &DreamModule,
    instrs: &[Instruction],
    idx: usize,
) -> Option<StaticAppendNilRhsWindow> {
    let end = idx.checked_add(4)?;
    let Instruction::Move {
        src: Operand::Register(Register::Y(_)),
        dst: Register::X(0),
    } = instrs.get(end)?
    else {
        return None;
    };

    let [
        Instruction::Move {
            src: Operand::Register(Register::X(src_x)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(rhs),
            dst: Register::X(1),
        },
        append,
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(dst_x),
        },
    ] = instrs.get(idx..end)?
    else {
        return None;
    };

    if src_x != dst_x
        || !matches!(**rhs, ModuleValue::Nil)
        || !is_static_append_call_ext(module, append)
    {
        return None;
    }

    let src_x = *src_x as usize;
    Some(StaticAppendNilRhsWindow {
        src_x,
        cacheable: append_nil_rhs_source_invariant(instrs, idx, end, src_x),
    })
}

pub(super) fn static_append_nil_rhs_frame_window(
    module: &DreamModule,
    instrs: &[Instruction],
    idx: usize,
    self_loop_label: u32,
    self_loop_arity: u32,
) -> Option<StaticAppendNilRhsFrameWindow> {
    let append_idx = idx.checked_add(2)?;
    let restore_idx = idx.checked_add(6)?;
    let deallocate_idx = idx.checked_add(7)?;
    let call_idx = idx.checked_add(8)?;
    let [
        Instruction::Allocate { stack_need: 1, .. },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
    ] = instrs.get(idx..append_idx)?
    else {
        return None;
    };
    let append = static_append_nil_rhs_window(module, instrs, append_idx)?;
    let Instruction::Move {
        src: Operand::Register(Register::Y(0)),
        dst: Register::X(0),
    } = instrs.get(restore_idx)?
    else {
        return None;
    };
    let Instruction::Deallocate { n: 1 } = instrs.get(deallocate_idx)? else {
        return None;
    };
    let Instruction::CallOnly { arity, label } = instrs.get(call_idx)? else {
        return None;
    };

    (append.cacheable && *arity == self_loop_arity && label.0 == self_loop_label).then_some(
        StaticAppendNilRhsFrameWindow {
            append_src_x: append.src_x,
            end: call_idx,
        },
    )
}

fn append_nil_rhs_source_invariant(
    instrs: &[Instruction],
    window_start: usize,
    window_end: usize,
    src_x: usize,
) -> bool {
    if src_x == 0 {
        return false;
    }

    instrs.iter().enumerate().all(|(idx, instr)| {
        (idx >= window_start && idx < window_end) || !instruction_writes_x(instr, src_x)
    })
}

fn instruction_writes_x(instr: &Instruction, x: usize) -> bool {
    fn reg_is_x(reg: &Register, x: usize) -> bool {
        matches!(reg, Register::X(n) if *n as usize == x)
    }

    match instr {
        Instruction::Move { dst, .. }
        | Instruction::GcBif2 { dst, .. }
        | Instruction::GcBif1 { dst, .. }
        | Instruction::GcBif3 { dst, .. }
        | Instruction::Bif2 { dst, .. }
        | Instruction::Bif1 { dst, .. }
        | Instruction::Bif3 { dst, .. }
        | Instruction::Bif0 { dst, .. }
        | Instruction::PutList { dst, .. }
        | Instruction::PutTuple { dst, .. }
        | Instruction::GetTupleElement { dst, .. }
        | Instruction::GetRecordField { dst, .. }
        | Instruction::PutRecord { dst, .. }
        | Instruction::BsStartMatch3 { dst, .. }
        | Instruction::BsStartMatch4 { dst, .. }
        | Instruction::LoopRec { dst, .. } => reg_is_x(dst, x),
        Instruction::GetRecordElements { elements, .. } => {
            elements.iter().any(|(_, dst)| reg_is_x(dst, x))
        }
        // bs_match extracts fields into the per-command destination registers.
        Instruction::BsMatch { commands, .. } => {
            !commands
                .iter()
                .any(|command| matches!(command, BsMatchCommand::NeverMatches))
                && commands
                    .iter()
                    .filter_map(bs_command_dst)
                    .any(|dst| reg_is_x(&dst, x))
        }
        Instruction::Swap { a, b } => reg_is_x(a, x) || reg_is_x(b, x),
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::NifStartBifIntercept { .. }
        | Instruction::Send => true,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ListFilterRemNeZeroPlan {
    pub(super) cost_pack: u64,
}

pub(super) fn list_filter_rem_ne_zero_plan(
    func_ir: &FunctionIr,
    instrs: &[Instruction],
    bif_table: &BifTable,
) -> Option<ListFilterRemNeZeroPlan> {
    if instrs.len() < 17 {
        return None;
    }

    let loop_label = match instrs.first()? {
        Instruction::Label { n } if *n == func_ir.entry.0 => *n,
        _ => return None,
    };

    let (fail_to_nil, fail_to_skip) = match (
        instrs.get(1)?,
        instrs.get(2)?,
        instrs.get(3)?,
        instrs.get(4)?,
    ) {
        (
            Instruction::IsNonemptyList {
                fail,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::GetList {
                src: Operand::Register(Register::X(0)),
                hd: Register::X(2),
                tl: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: rem_fail,
                bif,
                a: Operand::Register(Register::X(2)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(3),
                ..
            },
            Instruction::IsNeExact {
                fail: ne_fail,
                a: Operand::Register(Register::X(3)),
                b: Operand::Literal(zero),
            },
        ) if zero.as_small() == Some(0)
            && *rem_fail == *ne_fail
            && matches!(
                inspection_integer_opcode(bif_table, *bif),
                Some(InspectionIntegerOpcode::Rem)
            ) =>
        {
            (*fail, *ne_fail)
        }
        _ => return None,
    };

    match (
        instrs.get(5)?,
        instrs.get(6)?,
        instrs.get(7)?,
        instrs.get(8)?,
        instrs.get(9)?,
        instrs.get(10)?,
        instrs.get(11)?,
    ) {
        (
            Instruction::Allocate { stack_need: 1, .. },
            Instruction::Move {
                src: Operand::Register(Register::X(2)),
                dst: Register::Y(0),
            },
            Instruction::Call { arity: 2, label },
            Instruction::TestHeap {
                heap_need: 2,
                live: 1,
            },
            Instruction::PutList {
                head: Operand::Register(Register::Y(0)),
                tail: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ) if label.0 == loop_label => {}
        _ => return None,
    }

    match (instrs.get(12)?, instrs.get(13)?) {
        (Instruction::Label { n }, Instruction::CallOnly { arity: 2, label })
            if *n == fail_to_skip.0 && label.0 == loop_label => {}
        _ => return None,
    }

    match (instrs.get(14)?, instrs.get(15)?, instrs.get(16)?) {
        (
            Instruction::Label { n },
            Instruction::IsNil {
                fail: _,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Return,
        ) if *n == fail_to_nil.0 => {}
        _ => return None,
    }

    Some(ListFilterRemNeZeroPlan {
        cost_pack: pack_list_filter_costs(instrs)?,
    })
}

fn pack_list_filter_costs(instrs: &[Instruction]) -> Option<u64> {
    fn sum_cost(instrs: &[Instruction]) -> Option<u16> {
        let total: u32 = instrs.iter().map(StandardCost::cost).sum();
        u16::try_from(total).ok()
    }

    let prefix = sum_cost(instrs.get(0..5)?)?;
    let kept_tail = sum_cost(instrs.get(5..12)?)?;
    let skip_tail = sum_cost(instrs.get(12..14)?)?;
    let nil = sum_cost(instrs.get(14..17)?)?;

    Some(
        u64::from(prefix)
            | (u64::from(kept_tail) << 16)
            | (u64::from(skip_tail) << 32)
            | (u64::from(nil) << 48),
    )
}

pub(super) fn lower_list_filter_rem_ne_zero(
    jit_module: &mut impl Module,
    func_id: FuncId,
    plan: ListFilterRemNeZeroPlan,
) -> Context {
    let main_sig = main_sig(jit_module, None);

    let mut ctx = Context::new();
    ctx.func = Function::with_name_signature(UserFuncName::user(0, func_id.as_u32()), main_sig);

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
    let helper_abi = HelperCallAbi {
        signature: builder.import_signature(helper_sig(jit_module)),
        #[cfg(feature = "test-observability")]
        current_native: None,
    };
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);
    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let frame_ptr = builder.block_params(entry_block)[0];
    let ctx_ptr = builder.block_params(entry_block)[1];
    let list_x = builder.ins().iconst(I64, 0);
    let divisor_x = builder.ins().iconst(I64, 1);
    let cost_pack = builder.ins().iconst(I64, plan.cost_pack as i64);
    let status = emit_helper_call(
        &mut builder,
        &helper_abi,
        NativeHelper::FilterRemNeZero,
        [frame_ptr, ctx_ptr, list_x, divisor_x, cost_pack],
    );
    builder.ins().return_(&[status]);
    builder.finalize();

    ctx
}

pub(super) fn has_self_tail_backedge(module: &DreamModule, func_ir: &FunctionIr) -> bool {
    let (s, e) = function_instruction_range(module, func_ir);
    module.instructions[s..e].iter().any(|instr| {
        matches!(
            instr,
            Instruction::CallOnly { label, arity }
                if label.0 == func_ir.entry.0 && *arity == func_ir.arity
        )
    })
}

pub(super) fn fused_tail_cycle_admitted(module: &DreamModule, members: &[SccMember]) -> bool {
    if members.len() != 2 {
        return false;
    }

    let label_arities: HashMap<u32, u32> = members
        .iter()
        .map(|m| (m.func_ir.entry.0, m.func_ir.arity))
        .collect();
    let common_arity = members[0].func_ir.arity;
    if members.iter().any(|m| m.func_ir.arity != common_arity) {
        return false;
    }

    let mut seen_labels = HashSet::new();
    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        if !matches!(
            module.instructions.get(s),
            Some(Instruction::Label { n }) if *n == m.func_ir.entry.0
        ) {
            return false;
        }
        let mut saw_member_tail = false;
        for instr in &module.instructions[s..e] {
            match instr {
                Instruction::Label { n } if !seen_labels.insert(*n) => {
                    return false;
                }
                Instruction::Call { .. } => return false,
                Instruction::CallOnly { label, arity } => {
                    if label_arities.get(&label.0).copied() != Some(*arity) {
                        return false;
                    }
                    saw_member_tail = true;
                }
                _ => {}
            }
        }
        if !saw_member_tail {
            return false;
        }
    }

    true
}

pub(super) fn fused_non_tail_scc_admitted(module: &DreamModule, members: &[SccMember]) -> bool {
    let member_labels: HashSet<u32> = members.iter().map(|m| m.func_ir.entry.0).collect();
    let mut saw_member_call = false;

    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        if !matches!(
            module.instructions.get(s),
            Some(Instruction::Label { n }) if *n == m.func_ir.entry.0
        ) {
            return false;
        }
        for instr in &module.instructions[s..e] {
            match instr {
                Instruction::Call { label, .. } if member_labels.contains(&label.0) => {
                    saw_member_call = true;
                }
                Instruction::CallOnly { label, .. } if member_labels.contains(&label.0) => {
                    return false;
                }
                _ => {}
            }
        }
    }

    saw_member_call
}

pub(super) fn fused_non_tail_typed_hot_admitted(
    module: &DreamModule,
    members: &[SccMember],
    bif_table: &BifTable,
) -> bool {
    fused_non_tail_typed_hot_admitted_for(module, members, bif_table, RecursionAdmission::Legacy)
}

pub(super) fn fused_non_tail_typed_hot_admitted_for(
    module: &DreamModule,
    members: &[SccMember],
    bif_table: &BifTable,
    admission: RecursionAdmission,
) -> bool {
    if members.iter().any(|m| !(1..=2).contains(&m.func_ir.arity)) {
        return false;
    }

    let mut saw_member_call = false;

    for m in members {
        let (s, e) = function_instruction_range(module, &m.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            match instr {
                Instruction::Label { .. }
                | Instruction::Line { .. }
                | Instruction::DebugLine { .. }
                | Instruction::TestHeap { .. }
                | Instruction::Return => {}
                Instruction::SelectVal { src, cases, .. } => {
                    if !matches!(src, Operand::Register(Register::X(0)))
                        || small_int_select_cases(cases).is_none()
                    {
                        return false;
                    }
                }
                Instruction::IsInteger { src, .. } => {
                    if !matches!(src, Operand::Register(Register::X(0))) {
                        return false;
                    }
                }
                Instruction::IsEqExact { a, b, .. }
                | Instruction::IsGe { a, b, .. }
                | Instruction::IsLt { a, b, .. } => {
                    if !typed_hot_fixnum_guard_operand(a) || !typed_hot_fixnum_guard_operand(b) {
                        return false;
                    }
                }
                Instruction::GcBif2 { bif, a, b, dst, .. }
                | Instruction::Bif2 { bif, a, b, dst, .. } => {
                    if !matches!(*dst, Register::X(0) | Register::X(1))
                        || !matches!(
                            inspection_integer_opcode(bif_table, *bif),
                            Some(
                                InspectionIntegerOpcode::Add
                                    | InspectionIntegerOpcode::Sub
                                    | InspectionIntegerOpcode::Mul
                            )
                        )
                        || !typed_hot_arith_operand(a)
                        || !typed_hot_arith_operand(b)
                    {
                        return false;
                    }
                }
                Instruction::Allocate { stack_need, .. } if *stack_need == 1 => {}
                Instruction::Deallocate { n } if *n == 1 => {}
                Instruction::Move { src, dst } => {
                    if !typed_hot_move_admitted(src, *dst) {
                        return false;
                    }
                }
                Instruction::Call { label, arity } => {
                    if !members.iter().any(|member| {
                        member.func_ir.entry == *label && member.func_ir.arity == *arity
                    }) {
                        return false;
                    }
                    let y_len = m
                        .y_depth
                        .get(local_idx)
                        .copied()
                        .or_else(|| m.y_depth.get(local_idx + 1).copied())
                        .unwrap_or(0);
                    if y_len != 1 {
                        return false;
                    }
                    saw_member_call = true;
                }
                Instruction::CallExt { .. } if admission == RecursionAdmission::IntegerBody => {}
                Instruction::FuncInfo { .. } => return false,
                _ => return false,
            }
        }
    }

    saw_member_call
}

fn typed_hot_fixnum_guard_operand(op: &Operand) -> bool {
    matches!(
        op,
        Operand::Register(Register::X(0) | Register::X(1))
            | Operand::Register(Register::Y(0))
            | Operand::Literal(_)
    ) && classify_fixnum_operand(op).is_some()
}

fn typed_hot_arith_operand(op: &Operand) -> bool {
    typed_hot_fixnum_guard_operand(op)
}

fn typed_hot_move_admitted(src: &Operand, dst: Register) -> bool {
    match (src, dst) {
        (Operand::Register(Register::X(0) | Register::X(1)), Register::X(0) | Register::X(1)) => {
            true
        }
        (Operand::Register(Register::X(0) | Register::X(1)), Register::Y(0))
        | (Operand::Register(Register::Y(0)), Register::X(0) | Register::X(1)) => true,
        (Operand::Literal(t), Register::X(0) | Register::X(1)) => t.as_small().is_some(),
        _ => false,
    }
}

/// Return the order-independent identity of one shared fused SCC body.
///
/// `recursion_scc` intentionally puts the requested head first, so neither the
/// slice head nor traversal order is persistent identity. Admission guarantees
/// a non-empty SCC and unique entry labels; its minimum entry label therefore
/// identifies the same member set for every requested head and permutation.
pub(super) fn canonical_fused_body_identity(members: &[SccMember]) -> NativeFunctionIdentity {
    let entry_label = members
        .iter()
        .map(|member| member.func_ir.entry.0)
        .min()
        .expect("shared fused SCC admission guarantees at least one member");
    NativeFunctionIdentity::new(entry_label, NativeFunctionRole::FusedBody)
}

pub(super) fn fused_non_tail_entry_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
    entry_idx: usize,
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(members.len());
    order.push(entry_idx);
    for idx in 0..members.len() {
        if idx != entry_idx {
            order.push(idx);
        }
    }

    let total_len: usize = order
        .iter()
        .map(|&idx| {
            let (s, e) = function_instruction_range(module, &members[idx].func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for idx in order {
        let member = &members[idx];
        let (s, e) = function_instruction_range(module, &member.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            instrs.push(instr.clone());
            source_ips.push(s + local_idx);
            y_depth.push(member.y_depth[local_idx]);
        }
    }

    (instrs, source_ips, y_depth)
}

pub(super) fn fused_non_tail_shared_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let total_len: usize = members
        .iter()
        .map(|m| {
            let (s, e) = function_instruction_range(module, &m.func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for member in members {
        let (s, e) = function_instruction_range(module, &member.func_ir);
        for (local_idx, instr) in module.instructions[s..e].iter().enumerate() {
            instrs.push(instr.clone());
            source_ips.push(s + local_idx);
            y_depth.push(member.y_depth[local_idx]);
        }
    }

    (instrs, source_ips, y_depth)
}

pub(super) fn fused_tail_body_inputs(
    module: &DreamModule,
    members: &[SccMember],
    entry_idx: usize,
) -> (Vec<Instruction>, Vec<usize>, Vec<usize>) {
    let mut order = Vec::with_capacity(members.len());
    order.push(entry_idx);
    order.extend((0..members.len()).filter(|&i| i != entry_idx));

    let total_len = order
        .iter()
        .map(|&i| {
            let (s, e) = function_instruction_range(module, &members[i].func_ir);
            e - s
        })
        .sum();
    let mut instrs = Vec::with_capacity(total_len);
    let mut source_ips = Vec::with_capacity(total_len);
    let mut y_depth = Vec::with_capacity(total_len);

    for i in order {
        let (s, e) = function_instruction_range(module, &members[i].func_ir);
        instrs.extend(module.instructions[s..e].iter().cloned());
        source_ips.extend(s..e);
        y_depth.extend_from_slice(&members[i].y_depth);
    }

    debug_assert_eq!(instrs.len(), source_ips.len());
    debug_assert_eq!(instrs.len(), y_depth.len());
    (instrs, source_ips, y_depth)
}

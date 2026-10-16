//! Unboxed-lattice tracking of raw fixnum X/Y registers across self-tail loops.

use super::*;

// ---------------------------------------------------------------------------
// Tier-2 cross-op unboxed lattice (carry raw i61 accumulators across the S3b
// self-tail-loop backedge so the body operates on raw values, not tagged Terms)
// ---------------------------------------------------------------------------

/// Tracks X-registers whose current value is available as a raw i64 SSA value
/// (known fixnum), eliding the per-op load + tag-guard + shift-extract + store
/// roundtrip. Active within a self-tail loop body between the loop-header PHI
/// and the backedge flush.
///
/// The lattice has two soundness invariants:
///   1. **X-coherence at backedge / non-lattice read**: any X register in the
///      lattice may have a STALE boxed occupant in the slab (the body wrote the
///      raw SSA value to the lattice, not the slab). Before the backedge (for
///      yield coherence) or before any shim that reads the slab, the lattice
///      must be FLUSHED: `emit_store_int` writes the boxed value so the slab is
///      coherent again, using the inline fixnum store before the shim fallback.
///   2. **PHI correctness**: the loop-header PHI has one i64 block param per
///      accumulator. The entry edge guards each accumulator is fixnum at loop
///      entry (deopt otherwise); the backedge edge supplies the raw value from
///      the lattice (or loads + guards from the slab if the accumulator was
///      written outside the lattice and is not in the map). Both edges feed the
///      same block params, so the body sees a uniform raw SSA value for each
///      accumulator on every iteration.
#[derive(Default)]
pub(super) struct UnboxedLattice {
    /// X-register index -> raw i64 SSA value. Present iff the register's current
    /// value is a known fixnum available as a raw SSA value.
    pub(super) vals: HashMap<usize, cranelift_codegen::ir::Value>,
    /// X-register index -> proven signed lower bound for the raw value.
    pub(super) x_lower_bounds: HashMap<usize, i64>,
    /// Y-register index -> raw i64 SSA value. Used by the typed fused-recursion
    /// path for the single saved continuation payload, avoiding a hot boxed
    /// Y-stack store/load pair.
    pub(super) y_vals: HashMap<usize, cranelift_codegen::ir::Value>,
    /// Y-register index -> proven signed lower bound for the raw value.
    pub(super) y_lower_bounds: HashMap<usize, i64>,
    /// Whether the loop-header PHI is established. When true, the fixnum-arith
    /// fast path records its raw result in `vals` and skips the X-slab store
    /// (the box is deferred to the backedge flush or a non-lattice read). When
    /// false, the fast path stores through `emit_store_int`.
    pub(super) active: bool,
    /// Whether a successful fixnum guard on an X operand may populate `vals`.
    /// Used only for recursion-mode tail cycles; broad caching regresses
    /// non-tail recursion by changing more branch-local code shape than it
    /// saves.
    pub(super) cache_guarded_x_operands: bool,
}

pub(super) fn set_lattice_x(
    lattice: &mut UnboxedLattice,
    x: usize,
    value: cranelift_codegen::ir::Value,
) {
    lattice.vals.insert(x, value);
    lattice.x_lower_bounds.remove(&x);
}

pub(super) fn set_lattice_x_with_lower(
    lattice: &mut UnboxedLattice,
    x: usize,
    value: cranelift_codegen::ir::Value,
    lower: Option<i64>,
) {
    set_lattice_x(lattice, x, value);
    if let Some(lower) = lower {
        lattice.x_lower_bounds.insert(x, lower);
    }
}

pub(super) fn remove_lattice_x(lattice: &mut UnboxedLattice, x: usize) {
    lattice.vals.remove(&x);
    lattice.x_lower_bounds.remove(&x);
}

pub(super) fn set_lattice_y(
    lattice: &mut UnboxedLattice,
    y: usize,
    value: cranelift_codegen::ir::Value,
) {
    lattice.y_vals.insert(y, value);
    lattice.y_lower_bounds.remove(&y);
}

pub(super) fn set_lattice_y_with_lower(
    lattice: &mut UnboxedLattice,
    y: usize,
    value: cranelift_codegen::ir::Value,
    lower: Option<i64>,
) {
    set_lattice_y(lattice, y, value);
    if let Some(lower) = lower {
        lattice.y_lower_bounds.insert(y, lower);
    }
}

pub(super) fn remove_lattice_y(lattice: &mut UnboxedLattice, y: usize) {
    lattice.y_vals.remove(&y);
    lattice.y_lower_bounds.remove(&y);
}

pub(super) fn clear_lattice_x(lattice: &mut UnboxedLattice) {
    lattice.vals.clear();
    lattice.x_lower_bounds.clear();
}

pub(super) fn clear_lattice_y(lattice: &mut UnboxedLattice) {
    lattice.y_vals.clear();
    lattice.y_lower_bounds.clear();
}

pub(super) fn clear_lattice_values(lattice: &mut UnboxedLattice) {
    clear_lattice_x(lattice);
    clear_lattice_y(lattice);
}

pub(super) fn tighten_x_lower_bound(lattice: &mut UnboxedLattice, x: usize, lower: i64) {
    if !lattice.vals.contains_key(&x) {
        return;
    }
    lattice
        .x_lower_bounds
        .entry(x)
        .and_modify(|old| *old = (*old).max(lower))
        .or_insert(lower);
}

pub(super) fn tighten_y_lower_bound(lattice: &mut UnboxedLattice, y: usize, lower: i64) {
    if !lattice.y_vals.contains_key(&y) {
        return;
    }
    lattice
        .y_lower_bounds
        .entry(y)
        .and_modify(|old| *old = (*old).max(lower))
        .or_insert(lower);
}

/// Determine whether a self-tail loop body is eligible for the unboxed lattice.
///
/// The check is a conservative path-sensitive abstract interpretation: it
/// tracks which X-registers are "known fixnum" (in the lattice), starting with
/// the accumulators `x[0..arity]`. A register enters the lattice when written
/// by a fixnum-arith op (`+`/`-`/`*` with classifiable operands, X-reg dst) or a
/// `Move` from another lattice register / fixnum literal. Any other write
/// removes that X-register from the lattice.
///
/// The load-bearing check is at the self-tail backedge: every accumulator must
/// be known fixnum on every path that reaches the backedge. Exit paths
/// (`Return`, non-self tail calls, deopt-only labels) may write non-fixnum
/// accumulator values because those values cannot feed the loop-header PHI.
pub(super) fn lattice_eligible(
    module: &DreamModule,
    instrs: &[Instruction],
    self_loop: SelfLoop,
    bif_table: &BifTable,
) -> bool {
    lattice_eligible_for_ext(module, instrs, self_loop.label, self_loop.arity, bif_table)
}

pub(super) fn leaf_lattice_eligible(instrs: &[Instruction], bif_table: &BifTable) -> bool {
    let mut saw_fast_arith = false;
    for instr in instrs {
        match instr {
            Instruction::Label { .. }
            | Instruction::FuncInfo { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::TestHeap { .. }
            | Instruction::Return => {}
            Instruction::Move { src, dst } if leaf_lattice_move_eligible(src, *dst) => {}
            Instruction::GcBif2 { bif, a, b, dst, .. }
            | Instruction::Bif2 { bif, a, b, dst, .. }
                if fixnum_arith_write(*bif, a, b, *dst, bif_table) =>
            {
                saw_fast_arith = true;
            }
            _ => return false,
        }
    }
    saw_fast_arith
}

fn leaf_lattice_move_eligible(src: &Operand, dst: Register) -> bool {
    matches!(dst, Register::X(_))
        && match src {
            Operand::Register(Register::X(_)) => true,
            Operand::Literal(t) => t.as_small().is_some(),
            _ => false,
        }
}

pub(super) fn segment_lattice_eligible(instrs: &[Instruction], bif_table: &BifTable) -> bool {
    instrs.iter().any(|instr| match instr {
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            fixnum_arith_write(*bif, a, b, *dst, bif_table)
        }
        _ => false,
    })
}

fn fixnum_arith_write(
    bif: dreamvm_term::BifRef,
    a: &Operand,
    b: &Operand,
    dst: Register,
    bif_table: &BifTable,
) -> bool {
    matches!(dst, Register::X(_))
        && inspection_integer_opcode(bif_table, bif)
            .map(|op| {
                matches!(
                    op,
                    InspectionIntegerOpcode::Add
                        | InspectionIntegerOpcode::Sub
                        | InspectionIntegerOpcode::Mul
                )
            })
            .unwrap_or(false)
        && classify_fixnum_operand(a).is_some()
        && classify_fixnum_operand(b).is_some()
}

#[cfg(test)]
pub(super) fn lattice_eligible_for(
    module: &DreamModule,
    instrs: &[Instruction],
    loop_label: u32,
    loop_arity: u32,
    bif_table: &BifTable,
) -> bool {
    lattice_eligible_for_ext(module, instrs, loop_label, loop_arity, bif_table)
}

#[derive(Clone, Default)]
struct LatticeFacts {
    x: HashSet<usize>,
    y: HashSet<usize>,
}

fn lattice_eligible_for_ext(
    module: &DreamModule,
    instrs: &[Instruction],
    loop_label: u32,
    loop_arity: u32,
    bif_table: &BifTable,
) -> bool {
    let arity = loop_arity as usize;
    let mut labels = HashMap::new();
    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            labels.insert(*n, idx);
        }
    }

    let mut work = VecDeque::new();
    work.push_back((
        0usize,
        LatticeFacts {
            x: (0..arity).collect::<HashSet<usize>>(),
            y: HashSet::new(),
        },
    ));
    let mut seen: HashSet<(usize, Vec<usize>, Vec<usize>)> = HashSet::new();
    let mut reached_backedge = false;

    while let Some((idx, mut facts)) = work.pop_front() {
        if idx >= instrs.len() {
            continue;
        }
        let mut key_x: Vec<usize> = facts.x.iter().copied().collect();
        let mut key_y: Vec<usize> = facts.y.iter().copied().collect();
        key_x.sort_unstable();
        key_y.sort_unstable();
        if !seen.insert((idx, key_x, key_y)) {
            continue;
        }

        let instr = &instrs[idx];
        let before = facts.clone();
        lattice_transfer(module, instr, &mut facts, bif_table);
        let branch_facts = lattice_branch_known(instr, &before, &facts);

        if matches!(instr, Instruction::CallOnly { label, arity: a }
            if label.0 == loop_label && *a == loop_arity)
        {
            reached_backedge = true;
            if !(0..arity).all(|i| facts.x.contains(&i)) {
                return false;
            }
            continue;
        }

        match instr {
            Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::ApplyLast { .. } => {}
            Instruction::Jump { label } => {
                push_lattice_label(&labels, &mut work, label.0, &facts);
            }
            Instruction::SelectVal { .. } | Instruction::SelectTupleArity { .. } => {
                for label in branch_target_labels(instr) {
                    push_lattice_label(&labels, &mut work, label, branch_facts);
                }
            }
            _ => {
                for label in branch_target_labels(instr) {
                    push_lattice_label(&labels, &mut work, label, branch_facts);
                }
                work.push_back((idx + 1, facts));
            }
        }
    }

    reached_backedge
}

fn push_lattice_label(
    labels: &HashMap<u32, usize>,
    work: &mut VecDeque<(usize, LatticeFacts)>,
    label: u32,
    facts: &LatticeFacts,
) {
    if label == 0 {
        return;
    }
    if let Some(&target) = labels.get(&label) {
        work.push_back((target, facts.clone()));
    }
}

fn lattice_branch_known<'a>(
    instr: &Instruction,
    before: &'a LatticeFacts,
    after: &'a LatticeFacts,
) -> &'a LatticeFacts {
    match instr {
        Instruction::GcBif2 { .. }
        | Instruction::Bif2 { .. }
        | Instruction::GcBif1 { .. }
        | Instruction::Bif1 { .. }
        | Instruction::GcBif3 { .. }
        | Instruction::Bif3 { .. }
        | Instruction::GetMapElements { .. }
        | Instruction::GetRecordElements { .. }
        | Instruction::GetRecordField { .. } => before,
        _ => after,
    }
}

fn lattice_transfer(
    module: &DreamModule,
    instr: &Instruction,
    facts: &mut LatticeFacts,
    bif_table: &BifTable,
) {
    let invalidate_x = |reg: Register, facts: &mut LatticeFacts| {
        if let Register::X(i) = reg {
            facts.x.remove(&(i as usize));
        }
    };
    let invalidate_y = |reg: Register, facts: &mut LatticeFacts| {
        if let Register::Y(i) = reg {
            facts.y.remove(&(i as usize));
        }
    };

    match instr {
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            if let Register::X(i) = dst {
                let i = *i as usize;
                let fast = fixnum_arith_write(*bif, a, b, *dst, bif_table);
                if fast {
                    facts.x.insert(i);
                } else {
                    facts.x.remove(&i);
                }
            }
        }
        Instruction::Move {
            src,
            dst: Register::X(i),
        } => {
            let i = *i as usize;
            match src {
                Operand::Register(Register::X(j)) if facts.x.contains(&(*j as usize)) => {
                    facts.x.insert(i);
                }
                Operand::Register(Register::Y(j)) if facts.y.contains(&(*j as usize)) => {
                    facts.x.insert(i);
                }
                Operand::Literal(t) if t.as_small().is_some() => {
                    facts.x.insert(i);
                }
                _ => {
                    facts.x.remove(&i);
                }
            }
        }
        Instruction::Move {
            src,
            dst: Register::Y(i),
        } => {
            let i = *i as usize;
            match src {
                Operand::Register(Register::X(j)) if facts.x.contains(&(*j as usize)) => {
                    facts.y.insert(i);
                }
                Operand::Register(Register::Y(j)) if facts.y.contains(&(*j as usize)) => {
                    facts.y.insert(i);
                }
                Operand::Literal(t) if t.as_small().is_some() => {
                    facts.y.insert(i);
                }
                _ => {
                    facts.y.remove(&i);
                }
            }
        }
        Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Deallocate { .. } => {
            facts.y.clear();
        }
        instr if is_static_append_call_ext(module, instr) => {
            facts.x.remove(&0);
        }
        Instruction::GcBif1 { dst, .. }
        | Instruction::Bif1 { dst, .. }
        | Instruction::GcBif3 { dst, .. }
        | Instruction::Bif3 { dst, .. }
        | Instruction::Bif0 { dst, .. }
        | Instruction::GetTupleElement { dst, .. }
        | Instruction::GetHd { dst, .. }
        | Instruction::GetTl { dst, .. }
        | Instruction::PutList { dst, .. }
        | Instruction::PutTuple { dst, .. }
        | Instruction::PutMapAssoc { dst, .. }
        | Instruction::PutMapExact { dst, .. }
        | Instruction::GetRecordField { dst, .. }
        | Instruction::PutRecord { dst, .. }
        | Instruction::LoopRec { dst, .. }
        | Instruction::RecvMarkerReserve { dst } => {
            invalidate_x(*dst, facts);
            invalidate_y(*dst, facts);
        }
        Instruction::GetList { hd, tl, .. } => {
            invalidate_x(*hd, facts);
            invalidate_y(*hd, facts);
            invalidate_x(*tl, facts);
            invalidate_y(*tl, facts);
        }
        Instruction::GetMapElements { pairs, .. } => {
            for (_, dst) in pairs {
                invalidate_x(*dst, facts);
                invalidate_y(*dst, facts);
            }
        }
        Instruction::GetRecordElements { elements, .. } => {
            for (_, dst) in elements {
                invalidate_x(*dst, facts);
                invalidate_y(*dst, facts);
            }
        }
        Instruction::Swap {
            a: Register::X(a),
            b: Register::X(b),
        } => {
            let a = *a as usize;
            let b = *b as usize;
            let a_known = facts.x.contains(&a);
            let b_known = facts.x.contains(&b);
            match (a_known, b_known) {
                (true, true) => {}
                (true, false) => {
                    facts.x.remove(&a);
                    facts.x.insert(b);
                }
                (false, true) => {
                    facts.x.insert(a);
                    facts.x.remove(&b);
                }
                (false, false) => {}
            }
        }
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::NifStartBifIntercept { .. } => {
            // Native non-tail calls run over the caller's shared X bank. Until
            // eligibility has a callee-clobber summary, a call invalidates every
            // known X fact. The loop may regain eligibility by rewriting each
            // accumulator before the backedge.
            facts.x.clear();
            facts.y.clear();
        }
        Instruction::Send => {
            facts.x.remove(&0);
        }
        _ => {}
    }
}

/// Box every lattice value back into the X slab, then clear the lattice. Called
/// before the backedge (yield coherence: on a budget-yield the loop state must
/// be live in X), and before any shim that reads the slab directly (a
/// non-lattice op reading a register whose boxed occupant is stale).
#[allow(clippy::too_many_arguments)]
pub(super) fn flush_lattice(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &mut UnboxedLattice,
) {
    store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
    clear_lattice_values(lattice);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_lattice_values(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &UnboxedLattice,
) {
    let mut values: Vec<_> = lattice
        .vals
        .iter()
        .map(|(&index, &value)| (index, value))
        .collect();
    values.sort_unstable_by_key(|(index, _)| *index);
    for (i, v) in values {
        #[cfg(feature = "test-observability")]
        helper_abi.record_publication(
            builder,
            JitNativePublicationKind::LatticeXHomeSynchronization,
            Some(1),
            Some(0),
            Vec::new(),
        );
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, i);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn flush_lattice_x(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    lattice: &UnboxedLattice,
    x: usize,
) {
    let Some(&v) = lattice.vals.get(&x) else {
        return;
    };
    #[cfg(feature = "test-observability")]
    helper_abi.record_publication(
        builder,
        JitNativePublicationKind::LatticeXHomeSynchronization,
        Some(1),
        Some(0),
        Vec::new(),
    );
    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, v, x);
}

pub(super) fn emit_guarded_x_fixnum_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    x: usize,
) -> cranelift_codegen::ir::Value {
    let x_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
    let word = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), x_base, (x * 8) as i32);
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
    let ok = builder.create_block();
    builder.ins().brif(is_fix, ok, &[], deopt_block, &[]);
    builder.seal_block(ok);
    builder.switch_to_block(ok);
    builder.ins().sshr_imm(word, TAG_SHIFT as i64)
}

pub(super) fn record_lattice_operand(
    lattice: &mut UnboxedLattice,
    operand: &FixnumOperand,
    value: cranelift_codegen::ir::Value,
) {
    if !lattice.active || !lattice.cache_guarded_x_operands {
        return;
    }
    if let FixnumOperand::XReg(i) = operand {
        lattice.vals.entry(*i).or_insert(value);
    }
}

/// Store a raw integer result into an X slot.
///
/// The hot case is an in-range fixnum overwriting an existing fixnum. Both are
/// immediates, so codegen can write the tagged word directly without calling a
/// Rust shim or running a destructor. If the result needs bignum promotion or
/// the old slot owns heap data, branch to `shim_store_int`, which performs the
/// existing drop-safe store.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_store_int(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    value: cranelift_codegen::ir::Value,
    dst_x: usize,
) {
    let low_ok = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, value, FIXNUM_MIN);
    let high_check = builder.create_block();
    let slow = builder.create_block();
    let old_check = builder.create_block();
    let fast = builder.create_block();
    let done = builder.create_block();

    builder.ins().brif(low_ok, high_check, &[], slow, &[]);

    builder.seal_block(high_check);
    builder.switch_to_block(high_check);
    let high_ok = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThanOrEqual, value, FIXNUM_MAX);
    builder.ins().brif(high_ok, old_check, &[], slow, &[]);

    builder.seal_block(old_check);
    builder.switch_to_block(old_check);
    let x_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
    let slot_offset = (dst_x * 8) as i32;
    let old_word = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), x_base, slot_offset);
    let old_tag = builder.ins().band_imm(old_word, TAG_MASK as i64);
    let old_is_fixnum = builder
        .ins()
        .icmp_imm(IntCC::Equal, old_tag, SMALL_TAG as i64);
    builder.ins().brif(old_is_fixnum, fast, &[], slow, &[]);

    builder.seal_block(fast);
    builder.switch_to_block(fast);
    let shifted = builder.ins().ishl_imm(value, TAG_SHIFT as i64);
    let tagged = builder.ins().bor_imm(shifted, SMALL_TAG as i64);
    builder
        .ins()
        .store(MemFlagsData::trusted(), tagged, x_base, slot_offset);
    builder.ins().jump(done, &[]);

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    let dst_v = builder.ins().iconst(I64, dst_x as i64);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreInt,
        frame_ptr,
        ctx_ptr,
        value,
        dst_v,
        zero
    );
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

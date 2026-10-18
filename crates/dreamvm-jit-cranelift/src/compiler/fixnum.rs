//! Tier-2 fixnum arithmetic, comparison, select_val, and heap-need lowering.

use super::*;

// ---------------------------------------------------------------------------
// Tier-2 fixnum arithmetic fast path (increment 1: Add/Sub)
// ---------------------------------------------------------------------------

/// A `GcBif2`/`Bif2` operand as classified for the fixnum arithmetic fast path.
pub(super) enum FixnumOperand {
    /// An X-register: its tagged word is loaded and fixnum-guarded at runtime.
    XReg(usize),
    /// A Y-register: its tagged word is loaded inline from the Y stack
    /// (`y_regs[y_len-1-i]`, bounds-checked) and fixnum-guarded at runtime.
    /// This is the hot shape of every BODY-recursive accumulation (`fib`'s
    /// `+` reads one operand from the frame it saved across the first
    /// recursive call), so it must not fall off to `shim_bif2`.
    YReg(usize),
    /// A compile-time fixnum literal: its extracted i60 value (no runtime guard).
    LitValue(i64),
}

#[derive(Clone, Copy)]
pub(super) struct DiagnosticMachineSources {
    pub(super) guard: SourceLoc,
    pub(super) deopt: SourceLoc,
    pub(super) beam: SourceLoc,
}

/// Classify a `GcBif2`/`Bif2` operand for the fixnum fast path, or `None` to
/// fall back to the generic shim.
///
/// A non-integer literal (a float, atom, ...) returns `None`:
/// `+`/`-` on it is not integer arithmetic, so the generic BIF must run. A
/// A fixnum literal is resolved from its portable module scalar coordinate.
/// Compound image coordinates stay unavailable to this scalar fast path.
pub(super) fn classify_fixnum_operand(op: &Operand) -> Option<FixnumOperand> {
    match op {
        Operand::Register(Register::X(i)) => Some(FixnumOperand::XReg(*i as usize)),
        Operand::Register(Register::Y(i)) => Some(FixnumOperand::YReg(*i as usize)),
        Operand::Literal(t) => t.as_small().map(FixnumOperand::LitValue),
    }
}

/// Emit the extracted i60 value for one fixnum operand, plus its runtime guard.
///
/// For an X-register, loads the tagged word inline from the slab (base at
/// `X_REGS_OFFSET`, 8-byte stride), returns the fixnum-tag predicate
/// (`word & TAG_MASK == SMALL_TAG`) for the caller to branch on, and the
/// arithmetic value (`word >> TAG_SHIFT`, signed). For a literal the value is a
/// compile-time constant and there is no guard.
///
/// For a Y-register the slot is top-relative (`y_regs[y_len - 1 - i]`, the
/// shared shim/interp convention), so the emitted code loads `y_len`,
/// BOUNDS-CHECKS `i < y_len` (branching to `deopt_block` on violation -- an
/// out-of-live-frame Y read never occurs in loader-accepted BEAM, but an
/// unchecked underflowing index would be an out-of-slab load, so the branch is
/// the cheap sound fence), computes the slot address, and loads the tagged
/// word -- then the same fixnum guard as X. This terminates the current block
/// (the bounds brif); the builder is left positioned on the in-bounds
/// continuation.
fn fixnum_operand_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    fo: &FixnumOperand,
    lattice: &UnboxedLattice,
    diagnostics: Option<DiagnosticMachineSources>,
) -> (
    cranelift_codegen::ir::Value,
    Option<cranelift_codegen::ir::Value>,
) {
    match fo {
        FixnumOperand::LitValue(n) => {
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.beam);
            }
            (builder.ins().iconst(I64, *n), None)
        }
        FixnumOperand::XReg(i) => {
            // Lattice hit: the register's raw i64 SSA value is already known
            // (it was guarded at the loop-header PHI entry, or it is the result
            // of a prior fixnum-arith op in this iteration). No load, no guard,
            // no extract: the value is used directly.
            if lattice.active
                && let Some(&v) = lattice.vals.get(i)
            {
                return (v, None);
            }
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
            let x_base = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
            let word = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), x_base, (*i * 8) as i32);
            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
            let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
            (val, Some(is_fix))
        }
        FixnumOperand::YReg(i) => {
            if lattice.active
                && let Some(&v) = lattice.y_vals.get(i)
            {
                return (v, None);
            }
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
            let y_len = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
            // Bounds fence: i < y_len, else deopt (the load below would
            // otherwise underflow the top-relative index and read outside the
            // live slab).
            let in_bounds = builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, y_len, *i as i64);
            let ok = builder.create_block();
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.deopt);
            }
            builder.ins().brif(in_bounds, ok, &[], deopt_block, &[]);
            builder.seal_block(ok);
            builder.switch_to_block(ok);
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
            let y_base = builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
            // slot = y_len - 1 - i; addr = y_base + slot * 8.
            let slot = builder.ins().iadd_imm(y_len, -1 - (*i as i64));
            let off = builder.ins().ishl_imm(slot, 3);
            let addr = builder.ins().iadd(y_base, off);
            let word = builder.ins().load(I64, MemFlagsData::trusted(), addr, 0);
            let tag = builder.ins().band_imm(word, TAG_MASK as i64);
            let is_fix = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
            let val = builder.ins().sshr_imm(word, TAG_SHIFT as i64);
            (val, Some(is_fix))
        }
    }
}

fn operand_lower_bound(lattice: &UnboxedLattice, operand: &FixnumOperand) -> Option<i64> {
    match operand {
        FixnumOperand::LitValue(n) => Some(*n),
        FixnumOperand::XReg(i) => lattice.x_lower_bounds.get(i).copied(),
        FixnumOperand::YReg(i) => lattice.y_lower_bounds.get(i).copied(),
    }
}

pub(super) fn sub_literal_cannot_overflow(
    lattice: &UnboxedLattice,
    a: &FixnumOperand,
    b: &FixnumOperand,
) -> bool {
    let FixnumOperand::LitValue(rhs) = b else {
        return false;
    };
    if *rhs == 0 {
        return true;
    }
    *rhs > 0 && operand_lower_bound(lattice, a).is_some_and(|lower| lower >= *rhs)
}

fn arith_result_lower_bound(
    lattice: &UnboxedLattice,
    op: InspectionIntegerOpcode,
    a: &FixnumOperand,
    b: &FixnumOperand,
) -> Option<i64> {
    match op {
        InspectionIntegerOpcode::Sub => {
            let FixnumOperand::LitValue(rhs) = b else {
                return None;
            };
            let lhs = operand_lower_bound(lattice, a)?;
            lhs.checked_sub(*rhs)
        }
        _ => None,
    }
}

fn record_cmp_success_lower_bound(
    lattice: &mut UnboxedLattice,
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
) {
    if !lattice.active {
        return;
    }
    match (cc, a, b) {
        (IntCC::SignedGreaterThanOrEqual, FixnumOperand::XReg(i), FixnumOperand::LitValue(n)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThan, FixnumOperand::XReg(i), FixnumOperand::LitValue(n)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_x_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::SignedLessThanOrEqual, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedLessThan, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_x_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::Equal, FixnumOperand::XReg(i), FixnumOperand::LitValue(n))
        | (IntCC::Equal, FixnumOperand::LitValue(n), FixnumOperand::XReg(i)) => {
            tighten_x_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThanOrEqual, FixnumOperand::YReg(i), FixnumOperand::LitValue(n)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedGreaterThan, FixnumOperand::YReg(i), FixnumOperand::LitValue(n)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_y_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::SignedLessThanOrEqual, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        (IntCC::SignedLessThan, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            if let Some(lower) = n.checked_add(1) {
                tighten_y_lower_bound(lattice, *i, lower);
            }
        }
        (IntCC::Equal, FixnumOperand::YReg(i), FixnumOperand::LitValue(n))
        | (IntCC::Equal, FixnumOperand::LitValue(n), FixnumOperand::YReg(i)) => {
            tighten_y_lower_bound(lattice, *i, *n);
        }
        _ => {}
    }
}

/// Emit the fixnum `Add`/`Sub`/`Mul` fast path in place of a `shim_bif2` dispatch.
///
/// Both operands' i60 values are extracted (X-registers loaded + guarded,
/// literals folded, or -- when the unboxed lattice is active -- taken directly
/// from the lattice with no load/guard); each X-register guard chains to
/// `deopt_block` on a miss -- a non-fixnum operand is a *specialization* miss
/// (e.g. float arithmetic), NOT a BEAM guard failure, so it must re-run the
/// whole region in the interpreter rather than branch to the BIF fail label.
/// `Add`/`Sub` are exact in `i64` for two freshly-guarded i60 operands, so no
/// overflow check is needed when the lattice is INACTIVE; but the lattice
/// carries raw i64 accumulators across the S3b backedge, so when the lattice is
/// ACTIVE an operand may have grown beyond i60 and `Add`/`Sub` must detect
/// signed i64 overflow and deopt (the interpreter then builds the bignum). `Mul`
/// can overflow `i64` even for two i60 values, so it always deopts on overflow.
/// When the lattice is INACTIVE, `emit_store_int` writes an in-range fixnum
/// directly over an old fixnum slot and falls back to `shim_store_int` for
/// bignum promotion or heap-slot replacement, matching `InspectionIntegerOpcode::eval`. When
/// the lattice is ACTIVE, the raw result is recorded in the lattice and the box
/// is DEFERRED to the backedge flush (or a non-lattice read), so a chained
/// fixnum-arith op reads it with no load/guard/extract. On return the builder is
/// positioned on the fall-through (all-fixnum, non-overflowing) block, not
/// terminated.
pub(super) fn emit_fixnum_arith(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    op: InspectionIntegerOpcode,
    a: &FixnumOperand,
    b: &FixnumOperand,
    dst_x: usize,
    lattice: &mut UnboxedLattice,
    diagnostics: Option<DiagnosticMachineSources>,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice, diagnostics);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice, diagnostics);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        // Chain the fixnum guards: any miss deopts the whole region. The final
        // guard's taken-edge lands on `fast` (the all-fixnum path).
        let fast = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                fast
            };
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.deopt);
            }
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            // `next`'s only predecessor is this guard's branch, known now.
            builder.seal_block(next);
            builder.switch_to_block(next);
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.guard);
            }
        }
    }

    // Now on the all-fixnum path (either `fast`, or -- when both operands are
    // literals -- the original current block).
    record_lattice_operand(lattice, a, va);
    record_lattice_operand(lattice, b, vb);
    if let Some(sources) = diagnostics {
        builder.set_srcloc(sources.beam);
    }
    let r = match op {
        // For two freshly-guarded i60 operands the sum/difference cannot
        // overflow i64, so NO overflow check is needed when the lattice is
        // INACTIVE. When the lattice is ACTIVE it carries raw i64 accumulators
        // across the S3b backedge, so an operand may have grown beyond i60 over
        // iterations; detect signed i64 overflow and deopt so the interpreter
        // builds the bignum (mirrors the Mul overflow-deopt below).
        InspectionIntegerOpcode::Add => {
            if lattice.active {
                // Signed i64 overflow via the hardware flag: `sadd_overflow`
                // returns (sum, of) where `of` is set on signed over/underflow,
                // lowering to `add` + `seto` on x64 -- replacing the 4-op
                // xor-sign chain (bxor/bxor/band/icmp). Deopt on overflow so the
                // interpreter builds the bignum.
                let (sum, overflow) = builder.ins().sadd_overflow(va, vb);
                let ok = builder.create_block();
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.deopt);
                }
                builder.ins().brif(overflow, deopt_block, &[], ok, &[]);
                builder.seal_block(ok);
                builder.switch_to_block(ok);
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.beam);
                }
                sum
            } else {
                // Two freshly-guarded i60 operands: the sum is exact in i64.
                builder.ins().iadd(va, vb)
            }
        }
        InspectionIntegerOpcode::Sub => {
            if lattice.active && !sub_literal_cannot_overflow(lattice, a, b) {
                // Signed i64 overflow via the hardware flag: `ssub_overflow`
                // returns (diff, of) set on signed over/underflow (`sub` + `seto`
                // on x64), replacing the xor-sign chain. Deopt so the interpreter
                // builds the bignum.
                let (diff, overflow) = builder.ins().ssub_overflow(va, vb);
                let ok = builder.create_block();
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.deopt);
                }
                builder.ins().brif(overflow, deopt_block, &[], ok, &[]);
                builder.seal_block(ok);
                builder.switch_to_block(ok);
                if let Some(sources) = diagnostics {
                    builder.set_srcloc(sources.beam);
                }
                diff
            } else {
                builder.ins().isub(va, vb)
            }
        }
        // The product of two i60 values CAN exceed i64. Detect that with the
        // high half (`smulhi`): the low 64 bits are a faithful product iff the
        // high 64 bits equal the sign-extension of the low bits. On overflow,
        // DEOPT -- the interpreter's `InspectionIntegerOpcode::eval` `Mul` takes its `None`
        // (checked_mul overflow) branch and builds the full bignum. On no
        // overflow the i64 product goes to `store_int`, which boxes it as a
        // fixnum or (for an i60 < p <= i64 product) a bignum, matching eval's
        // `Some` branch with canonical integer construction.
        InspectionIntegerOpcode::Mul => {
            let lo = builder.ins().imul(va, vb);
            let hi = builder.ins().smulhi(va, vb);
            let sign = builder.ins().sshr_imm(lo, 63);
            let overflow = builder.ins().icmp(IntCC::NotEqual, hi, sign);
            let no_overflow = builder.create_block();
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.deopt);
            }
            builder
                .ins()
                .brif(overflow, deopt_block, &[], no_overflow, &[]);
            builder.seal_block(no_overflow);
            builder.switch_to_block(no_overflow);
            if let Some(sources) = diagnostics {
                builder.set_srcloc(sources.beam);
            }
            lo
        }
        // Bitwise band/bor/bxor: NO overflow check. A bitwise op on two i64
        // values never grows beyond i64 (the result's magnitude is bounded by the
        // operands'), and for two sign-extended i60 operands the result is itself
        // i60 (bits 59..63 stay uniform), so it is a valid fixnum. When the
        // lattice is active an operand may sit in (i60, i64] (a prior op that did
        // not overflow i64); `va op vb` on i64 is still the exact two's-complement
        // result and `emit_store_int`/the flush promotes it to a bignum if it
        // exceeds fixnum range -- byte-identical to `InspectionIntegerOpcode::eval`'s
        // canonical integer result (which likewise never overflows i64). This is why
        // the interpreter's InspectionIntegerOpcode added band/bor/bxor but deliberately left
        // bsl/bsr out (a shift CAN grow without bound).
        InspectionIntegerOpcode::Band => builder.ins().band(va, vb),
        InspectionIntegerOpcode::Bor => builder.ins().bor(va, vb),
        InspectionIntegerOpcode::Bxor => builder.ins().bxor(va, vb),
        // The caller gates on Add/Sub/Mul/Band/Bor/Bxor; no other op reaches here.
        _ => unreachable!("emit_fixnum_arith: op must be Add/Sub/Mul/Band/Bor/Bxor"),
    };
    if lattice.active {
        // Record the raw result in the lattice; the slab write is deferred to
        // the backedge flush (yield coherence) or a non-lattice read. A chained
        // fixnum-arith op reading `X[dst]` will take the lattice value directly,
        // eliding the load + guard + extract + store roundtrip.
        let lower = arith_result_lower_bound(lattice, op, a, b);
        set_lattice_x_with_lower(lattice, dst_x, r, lower);
    } else {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, r, dst_x);
    }
}

pub(super) fn fixnum_cmp_cc(op: InspectionIntegerOpcode) -> Option<IntCC> {
    match op {
        InspectionIntegerOpcode::Lt => Some(IntCC::SignedLessThan),
        InspectionIntegerOpcode::Gt => Some(IntCC::SignedGreaterThan),
        InspectionIntegerOpcode::Le => Some(IntCC::SignedLessThanOrEqual),
        InspectionIntegerOpcode::Ge => Some(IntCC::SignedGreaterThanOrEqual),
        InspectionIntegerOpcode::Eq | InspectionIntegerOpcode::ExactEq => Some(IntCC::Equal),
        InspectionIntegerOpcode::Ne | InspectionIntegerOpcode::ExactNe => Some(IntCC::NotEqual),
        _ => None,
    }
}

pub(super) fn small_int_select_cases(cases: &[(ModuleValue, Label)]) -> Option<Vec<(i64, Label)>> {
    if cases.is_empty() || cases.len() > JIT_SMALL_INT_SELECT_MAX_CASES {
        return None;
    }
    cases
        .iter()
        .map(|(case, label)| case.as_small().map(|n| (n, *label)))
        .collect()
}

pub(super) fn typed_hot_x0_value(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    lattice: &UnboxedLattice,
) -> cranelift_codegen::ir::Value {
    lattice
        .vals
        .get(&0)
        .copied()
        .unwrap_or_else(|| emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, 0))
}

pub(super) fn typed_hot_y0_value(lattice: &UnboxedLattice) -> cranelift_codegen::ir::Value {
    *lattice
        .y_vals
        .get(&0)
        .expect("typed hot-state branch with live Y0 must carry a raw Y0 payload")
}

pub(super) fn typed_hot_label_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    label: Label,
    typed_label_y_lens: &HashMap<u32, usize>,
    lattice: &UnboxedLattice,
    typed_budget: &mut HotBudget,
    cont_len: Option<Value>,
) -> Vec<BlockArg> {
    let Some(&y_len) = typed_label_y_lens.get(&label.0) else {
        return Vec::new();
    };
    let mut args = Vec::with_capacity(3 + usize::from(y_len > 0));
    args.push(BlockArg::from(typed_hot_x0_value(
        builder,
        frame_ptr,
        deopt_block,
        lattice,
    )));
    if y_len > 0 {
        args.push(BlockArg::from(typed_hot_y0_value(lattice)));
    }
    args.push(BlockArg::from(typed_budget.value(builder)));
    args.push(BlockArg::from(typed_hot_cont_len_value(cont_len)));
    args
}

pub(super) fn raw_lattice_branch_param_labels(
    instrs: &[Instruction],
    label_blocks: &HashMap<(u32, u32), Block>,
    inst_id: u32,
) -> BTreeSet<u32> {
    let mut supported = BTreeSet::new();
    let mut unsupported = BTreeSet::new();

    for instr in instrs {
        let is_supported = raw_lattice_supported_label_branch(instr);
        for label in branch_target_labels(instr) {
            if label == 0 || !label_blocks.contains_key(&(inst_id, label)) {
                continue;
            }
            if is_supported {
                supported.insert(label);
            } else {
                unsupported.insert(label);
            }
        }
    }

    supported
        .difference(&unsupported)
        .copied()
        .collect::<BTreeSet<u32>>()
}

fn raw_lattice_supported_label_branch(instr: &Instruction) -> bool {
    match instr {
        Instruction::IsEqExact { a, b, .. }
        | Instruction::IsGe { a, b, .. }
        | Instruction::IsLt { a, b, .. } => {
            classify_fixnum_operand(a).is_some() && classify_fixnum_operand(b).is_some()
        }
        _ => false,
    }
}

pub(super) fn raw_lattice_label_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    label: Label,
    raw_lattice_labels: &BTreeSet<u32>,
    arity: usize,
    lattice: &UnboxedLattice,
    raw_tail_budget: Option<&mut HotBudget>,
) -> Vec<BlockArg> {
    if !raw_lattice_labels.contains(&label.0) {
        return Vec::new();
    }
    let mut args = raw_lattice_x_branch_args(builder, frame_ptr, deopt_block, arity, lattice);
    if let Some(budget) = raw_tail_budget {
        args.push(BlockArg::from(budget.value(builder)));
    }
    args
}

pub(super) fn raw_lattice_x_branch_args(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    arity: usize,
    lattice: &UnboxedLattice,
) -> Vec<BlockArg> {
    let mut args = Vec::with_capacity(arity);
    for i in 0..arity {
        let value = lattice
            .vals
            .get(&i)
            .copied()
            .unwrap_or_else(|| emit_guarded_x_fixnum_value(builder, frame_ptr, deopt_block, i));
        args.push(BlockArg::from(value));
    }
    args
}

/// Emit a small integer `select_val` as a direct native comparison chain.
///
/// This is limited to the small-table tier where the interpreter intentionally
/// stays linear. Large dense integer tables have a separate indexing policy in
/// `DreamModule`; a native branch chain there would trade one shim call for
/// larger generated code. A non-integer scrutinee is a specialization miss and
/// deopts to the interpreter, which preserves exact `select_val` semantics for
/// floats, atoms, and heap terms.
pub(super) fn emit_small_int_select_val(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    state: &State,
    inst_id: u32,
    fail: &Label,
    cases: &[(i64, Label)],
    src: &FixnumOperand,
    lattice: &UnboxedLattice,
    typed_label_y_lens: Option<&HashMap<u32, usize>>,
    typed_budget: &mut HotBudget,
    typed_cont_len: Option<Value>,
) {
    let (value, guard) = fixnum_operand_value(builder, frame_ptr, deopt_block, src, lattice, None);
    if let Some(guard) = guard {
        let ok = builder.create_block();
        builder.ins().brif(guard, ok, &[], deopt_block, &[]);
        builder.seal_block(ok);
        builder.switch_to_block(ok);
    }

    for &(case_value, label) in cases {
        let case_v = builder.ins().iconst(I64, case_value);
        let eq = builder.ins().icmp(IntCC::Equal, value, case_v);
        let target = label_or_deopt(state, label, inst_id, deopt_block);
        let next = builder.create_block();
        let target_args = typed_label_y_lens
            .map(|lens| {
                typed_hot_label_branch_args(
                    builder,
                    frame_ptr,
                    deopt_block,
                    label,
                    lens,
                    lattice,
                    typed_budget,
                    typed_cont_len,
                )
            })
            .unwrap_or_default();
        builder.ins().brif(eq, target, &target_args, next, &[]);
        builder.seal_block(next);
        builder.switch_to_block(next);
    }

    let fail_block = label_or_deopt(state, *fail, inst_id, deopt_block);
    let fail_args = typed_label_y_lens
        .map(|lens| {
            typed_hot_label_branch_args(
                builder,
                frame_ptr,
                deopt_block,
                *fail,
                lens,
                lattice,
                typed_budget,
                typed_cont_len,
            )
        })
        .unwrap_or_default();
    builder.ins().jump(fail_block, &fail_args);
}

/// Emit the boolean-returning fixnum comparison BIF fast path.
///
/// For two fixnums, BEAM comparison BIFs reduce to a native signed integer
/// comparison. A non-fixnum operand is a specialization miss, so the region
/// deopts and the interpreter runs the full term-ordering or numeric-coercing
/// BIF. The result is a boolean atom stored into `X[dst]`, so any raw lattice
/// fact for that register is invalidated.
pub(super) fn emit_fixnum_cmp_bool(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
    dst_x: usize,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice, None);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice, None);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        let ok = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                ok
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    let held = builder.ins().icmp(cc, va, vb);
    let true_block = builder.create_block();
    let false_block = builder.create_block();
    let cont = builder.create_block();
    let dst_v = builder.ins().iconst(I64, dst_x as i64);
    builder.ins().brif(held, true_block, &[], false_block, &[]);
    builder.seal_block(true_block);
    builder.seal_block(false_block);

    builder.switch_to_block(true_block);
    let one = builder.ins().iconst(I64, 1);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreBool,
        frame_ptr,
        ctx_ptr,
        one,
        dst_v,
        zero
    );
    builder.ins().jump(cont, &[]);

    builder.switch_to_block(false_block);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::StoreBool,
        frame_ptr,
        ctx_ptr,
        zero,
        dst_v,
        zero
    );
    builder.ins().jump(cont, &[]);

    builder.seal_block(cont);
    builder.switch_to_block(cont);
    remove_lattice_x(lattice, dst_x);
}

/// Emit the fixnum comparison-guard fast path (`IsLt`/`IsGe`/integer
/// `IsEqExact`) in place of a shim call.
///
/// Both operands' i60 values are extracted (X-registers loaded + fixnum-guarded,
/// literals folded); each guard chains to `deopt_block` on a miss. On the
/// all-fixnum path a native signed `icmp` (`cc`) decides the guard: for two
/// fixnums BEAM term order IS numeric order, so `SignedLessThan` /
/// `SignedGreaterThanOrEqual` reproduce `IsLt`/`IsGe`, and `Equal` reproduces
/// integer exact equality. The comparison branches straight to `fail_block`
/// (guard did not hold) or falls through to a fresh continuation. A non-fixnum
/// operand deopts the whole region -- a float/mixed/term comparison is valid,
/// not a BEAM failure, so the interpreter must run the real comparison. On
/// return the builder is positioned on the (sealed) continuation.
pub(super) fn emit_fixnum_cmp(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    deopt_block: Block,
    fail_block: Block,
    fail_args: &[BlockArg],
    cc: IntCC,
    a: &FixnumOperand,
    b: &FixnumOperand,
    lattice: &mut UnboxedLattice,
) {
    let (va, ga) = fixnum_operand_value(builder, frame_ptr, deopt_block, a, lattice, None);
    let (vb, gb) = fixnum_operand_value(builder, frame_ptr, deopt_block, b, lattice, None);
    let guards: Vec<cranelift_codegen::ir::Value> = [ga, gb].into_iter().flatten().collect();

    if !guards.is_empty() {
        // Chain the fixnum guards: any miss deopts the whole region. The final
        // guard's taken-edge lands on the all-fixnum comparison block.
        let ok = builder.create_block();
        for (idx, g) in guards.iter().enumerate() {
            let next = if idx + 1 < guards.len() {
                builder.create_block()
            } else {
                ok
            };
            builder.ins().brif(*g, next, &[], deopt_block, &[]);
            builder.seal_block(next);
            builder.switch_to_block(next);
        }
    }

    record_lattice_operand(lattice, a, va);
    record_lattice_operand(lattice, b, vb);

    // All-fixnum path: the native comparison decides the guard.
    let held = builder.ins().icmp(cc, va, vb);
    let cont = builder.create_block();
    builder.ins().brif(held, cont, &[], fail_block, fail_args);
    builder.seal_block(cont);
    builder.switch_to_block(cont);
    record_cmp_success_lower_bound(lattice, cc, a, b);
}

/// Materialize two BIF arguments into X-register indices.
/// Literals are moved into X[1022] and X[1021] respectively.
/// Y-registers are never passed here: the pre-scan rejects them.
pub(super) fn materialize_two(
    state: &mut State,
    module: &DreamModule,
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    a: &Operand,
    b: &Operand,
) -> Result<(usize, usize), JitError> {
    let ai = match a {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source: spill Y[i] into scratch X[1022] via `move_y_x` (the same
        // immediate-before-use pattern as a literal spill), so the shim reads it
        // from X. Enables Y-frame arithmetic (e.g. fib's `+`/`-`).
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1022
        }
        Operand::Literal(value) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1022
        }
    };
    let bi = match b {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source -> scratch X[1021] (distinct from `a`'s 1022 so a two-Y
        // BIF does not alias).
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1021i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1021
        }
        Operand::Literal(value) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1021i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1021
        }
    };
    Ok((ai, bi))
}

pub(super) fn materialize_one(
    state: &mut State,
    module: &DreamModule,
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    a: &Operand,
) -> Result<usize, JitError> {
    Ok(match a {
        Operand::Register(Register::X(i)) => *i as usize,
        // Y-reg source -> spill into scratch X[1022] via `move_y_x`.
        Operand::Register(Register::Y(i)) => {
            let s = builder.ins().iconst(I64, *i as i64);
            let d = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                s,
                d,
                zero
            );
            1022
        }
        Operand::Literal(value) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, 1022i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralX,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
            1022
        }
    })
}

/// Extract X-register index or use `scratch` for Y-registers.
pub(super) fn x_or_scratch(reg: Register, scratch: usize) -> usize {
    match reg {
        Register::X(i) => i as usize,
        Register::Y(_) => scratch,
    }
}

#[derive(Clone, Copy)]
pub(super) enum HeapNeedFailure {
    /// Recursion and process-aware regions already own an instruction-boundary
    /// unwind/exit block with the right resume IP and Y-frame shape.
    Existing(Block),
    /// A leaf region resumes at this heap check instead of replaying the
    /// function's prefix. `y_len` is this activation's frame length, not the
    /// shared JIT Y-stack length, which may also contain inlined callers.
    LeafResume { resume_ip: usize, y_len: usize },
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_leaf_unwind_frames(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    current: InlineUnwindFrame,
    callers: &[InlineUnwindFrame],
) {
    for activation in std::iter::once(current).chain(callers.iter().rev().copied()) {
        let rip = builder.ins().iconst(I64, activation.resume_ip as i64);
        let y_len = builder.ins().iconst(I64, activation.y_len as i64);
        call_helper!(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            frame_ptr,
            ctx_ptr,
            rip,
            y_len,
            zero
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_heap_need_check(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    words: u32,
    fast_native_stack: bool,
    failure: HeapNeedFailure,
    lattice: &UnboxedLattice,
    inline_unwind: &[InlineUnwindFrame],
) {
    if words == 0 {
        return;
    }

    let cont = builder.create_block();
    let (fail, owns_fail) = match failure {
        HeapNeedFailure::Existing(block) if !lattice.active => (block, false),
        _ => (builder.create_block(), true),
    };
    let next_stack = fast_native_stack.then(|| {
        // The typed fused-recursion admission whitelist contains only raw
        // fixnum arithmetic, guards, moves, and stack operations. It deopts on
        // overflow before a boxed integer can be allocated, so the entry-time
        // heap occupancy behind `fast_stack_limit` stays exact for this path.
        let current =
            builder
                .ins()
                .load(I64, MemFlagsData::trusted(), frame_ptr, STACK_WORDS_OFFSET);
        let next = builder.ins().iadd_imm(current, i64::from(words));
        let limit = builder.ins().load(
            I64,
            MemFlagsData::trusted(),
            frame_ptr,
            FAST_STACK_LIMIT_OFFSET,
        );
        let fits = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, next, limit);
        let slow = builder.create_block();
        builder.ins().brif(fits, cont, &[], slow, &[]);
        builder.switch_to_block(slow);
        builder.seal_block(slow);
        next
    });

    let need = builder.ins().iconst(I64, i64::from(words));
    let shortfall = call_helper!(
        builder,
        helper_abi,
        NativeHelper::HeapNeed,
        frame_ptr,
        ctx_ptr,
        need,
        zero,
        zero
    );
    builder.ins().brif(shortfall, fail, &[], cont, &[]);

    if owns_fail {
        builder.switch_to_block(fail);
        builder.seal_block(fail);
        if lattice.active {
            store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
        }
        match failure {
            HeapNeedFailure::Existing(block) => {
                builder.ins().jump(block, &[]);
            }
            HeapNeedFailure::LeafResume { resume_ip, y_len } => {
                emit_leaf_unwind_frames(
                    builder,
                    helper_abi,
                    frame_ptr,
                    ctx_ptr,
                    zero,
                    InlineUnwindFrame { resume_ip, y_len },
                    inline_unwind,
                );
                let unwind = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
                builder.ins().return_(&[unwind]);
            }
        }
    }

    builder.switch_to_block(cont);
    builder.seal_block(cont);
    if let Some(next) = next_stack {
        builder
            .ins()
            .store(MemFlagsData::trusted(), next, frame_ptr, STACK_WORDS_OFFSET);
    }
}

/// Get the Cranelift Block for a label within inline instance `inst_id`, or the
/// deopt block if the label is `NO_FAIL` (0) or not defined in this instance.
pub(super) fn label_or_deopt(state: &State, label: Label, inst_id: u32, deopt: Block) -> Block {
    if label.0 == 0 {
        deopt
    } else {
        *state
            .label_blocks
            .get(&(inst_id, label.0))
            .unwrap_or(&deopt)
    }
}

pub(super) fn rec_source_ip(rec: &RecursionCtx, idx: usize, source_ips: Option<&[usize]>) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx).copied())
        .unwrap_or(rec.base_ip + idx)
}

pub(super) fn rec_source_ip_after(
    rec: &RecursionCtx,
    idx: usize,
    source_ips: Option<&[usize]>,
) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx + 1).copied())
        .unwrap_or_else(|| rec_source_ip(rec, idx, source_ips) + 1)
}

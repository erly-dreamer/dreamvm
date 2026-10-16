//! Helper-call ABI and the shared move, allocate, and deallocate emitters.

use super::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// One imported helper-call signature shared by every call in an emitted body.
pub(super) struct HelperCallAbi {
    pub(super) signature: SigRef,
    #[cfg(feature = "test-observability")]
    pub(super) current_native: Option<Rc<RefCell<CurrentNativeLoweringObservation>>>,
}

#[cfg(feature = "test-observability")]
impl HelperCallAbi {
    fn current_source(builder: &FunctionBuilder<'_>) -> Option<NativeSourceId> {
        NativeSourceId::from_cranelift_bits(builder.srcloc().bits())
    }

    pub(super) fn record_publication(
        &self,
        builder: &FunctionBuilder<'_>,
        kind: JitNativePublicationKind,
        x_words: Option<u32>,
        y_words: Option<u32>,
        frame_fields: Vec<JitNativeFrameField>,
    ) {
        let Some(observation) = self.current_native.as_ref() else {
            return;
        };
        observation
            .borrow_mut()
            .record_publication(PendingNativePublicationSite {
                source: Self::current_source(builder),
                kind,
                x_words,
                y_words,
                frame_fields,
            });
    }
}

/// Call a stable runtime-helper ordinal and return its i64 result.
macro_rules! call_helper {
    ($builder:expr, $abi:expr, $id:expr, $a0:expr, $a1:expr, $a2:expr, $a3:expr, $a4:expr) => {{ emit_helper_call($builder, $abi, $id, [$a0, $a1, $a2, $a3, $a4]) }};
}
pub(super) use call_helper;

pub(super) fn emit_helper_call(
    builder: &mut FunctionBuilder<'_>,
    abi: &HelperCallAbi,
    helper: NativeHelper,
    args: [Value; 5],
) -> Value {
    #[cfg(feature = "test-observability")]
    if let Some(observation) = abi.current_native.as_ref() {
        let source = HelperCallAbi::current_source(builder);
        observation.borrow_mut().record_helper(source, helper);
        let packed_low =
            |value| clif_iconst(builder.func, value).map(|packed| (packed & 0xffff_ffff) as u32);
        let publication = match helper {
            NativeHelper::SpillFrame => Some(PendingNativePublicationSite {
                source,
                kind: JitNativePublicationKind::UnwindMaterialization,
                x_words: Some(0),
                y_words: clif_iconst(builder.func, args[3])
                    .and_then(|words| u32::try_from(words).ok()),
                frame_fields: vec![
                    JitNativeFrameField::YLen,
                    JitNativeFrameField::StackWords,
                    JitNativeFrameField::UnwindBuffer,
                ],
            }),
            NativeHelper::TypedCurrentSpill => Some(PendingNativePublicationSite {
                source,
                kind: JitNativePublicationKind::UnwindMaterialization,
                x_words: Some(1),
                y_words: packed_low(args[4]),
                frame_fields: vec![
                    JitNativeFrameField::YLen,
                    JitNativeFrameField::StackWords,
                    JitNativeFrameField::UnwindBuffer,
                ],
            }),
            NativeHelper::RawTailUnwind => Some(PendingNativePublicationSite {
                source,
                kind: JitNativePublicationKind::UnwindMaterialization,
                x_words: packed_low(args[4]),
                y_words: Some(0),
                frame_fields: vec![
                    JitNativeFrameField::YLen,
                    JitNativeFrameField::StackWords,
                    JitNativeFrameField::UnwindBuffer,
                ],
            }),
            NativeHelper::ProcessExitContinue | NativeHelper::ProcessExitWait => {
                Some(PendingNativePublicationSite {
                    source,
                    kind: JitNativePublicationKind::ProcessExit,
                    x_words: Some(0),
                    y_words: packed_low(args[2]),
                    frame_fields: vec![
                        JitNativeFrameField::ProcessResumeIp,
                        JitNativeFrameField::ProcessStepTag,
                        JitNativeFrameField::YLen,
                        JitNativeFrameField::StackWords,
                        JitNativeFrameField::UnwindBuffer,
                    ],
                })
            }
            _ => None,
        };
        if let Some(publication) = publication {
            observation.borrow_mut().record_publication(publication);
        }
    }
    let runtime = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        args[1],
        CODE_CTX_RUNTIME_OFFSET,
    );
    let entries = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        runtime,
        RUNTIME_CTX_HELPERS_OFFSET,
    );
    let ordinal = usize::try_from(helper.ordinal().get()).expect("helper ordinal fits usize");
    let byte_offset = ordinal
        .checked_mul(std::mem::size_of::<
            crate::legacy_layout::LegacyHelperBindingLayout,
        >())
        .and_then(|offset| {
            offset.checked_add(crate::legacy_layout::LegacyHelperBindingLayout::ADDRESS_OFFSET)
        })
        .and_then(|offset| i32::try_from(offset).ok())
        .expect("runtime-helper address offset fits i32");
    let address = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        entries,
        byte_offset,
    );
    let call = builder.ins().call_indirect(abi.signature, address, &args);
    builder.inst_results(call)[0]
}

#[cfg(feature = "test-observability")]
fn clif_iconst(function: &Function, value: Value) -> Option<u64> {
    match function.dfg.value_def(value) {
        cranelift_codegen::ir::ValueDef::Result(inst, _) => match function.dfg.insts[inst] {
            cranelift_codegen::ir::InstructionData::UnaryImm {
                opcode: cranelift_codegen::ir::Opcode::Iconst,
                imm,
            } => Some(imm.bits() as u64),
            _ => None,
        },
        cranelift_codegen::ir::ValueDef::Union(left, right) => {
            let left = clif_iconst(function, left)?;
            (clif_iconst(function, right)? == left).then_some(left)
        }
        cranelift_codegen::ir::ValueDef::Param(_, _) => None,
    }
}

pub(super) fn emit_move(
    builder: &mut FunctionBuilder<'_>,
    state: &mut State,
    module: &DreamModule,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src: &Operand,
    dst: Register,
) -> Result<(), JitError> {
    match (src, dst) {
        (Operand::Register(Register::X(s)), Register::X(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXX,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::X(s)), Register::Y(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXY,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::Y(s)), Register::X(d)) => {
            let sv = builder.ins().iconst(I64, *s as i64);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                sv,
                dv,
                zero
            );
        }
        (Operand::Literal(value), Register::X(d)) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, d as i64);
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
        }
        (Operand::Literal(value), Register::Y(d)) => {
            let ptr = state.pin_module_value(module, value)?;
            let pv = load_material_address(builder, ctx_ptr, ptr);
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveLiteralY,
                frame_ptr,
                ctx_ptr,
                pv,
                dv,
                zero
            );
        }
        (Operand::Register(Register::Y(s)), Register::Y(d)) => {
            // Y->Y: use X[1023] as scratch.
            let sv = builder.ins().iconst(I64, *s as i64);
            let scratch = builder.ins().iconst(I64, 1023i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveYX,
                frame_ptr,
                ctx_ptr,
                sv,
                scratch,
                zero
            );
            let dv = builder.ins().iconst(I64, d as i64);
            call_helper!(
                builder,
                helper_abi,
                NativeHelper::MoveXY,
                frame_ptr,
                ctx_ptr,
                scratch,
                dv,
                zero
            );
        }
    }
    Ok(())
}

pub(super) fn emit_move_x_y_shim(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src_x: usize,
    dst_y: usize,
) {
    let sv = builder.ins().iconst(I64, src_x as i64);
    let dv = builder.ins().iconst(I64, dst_y as i64);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::MoveXY,
        frame_ptr,
        ctx_ptr,
        sv,
        dv,
        zero
    );
}

pub(super) fn emit_inline_allocate_one(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    deopt_block: Block,
    lattice: &UnboxedLattice,
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let cap = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_CAP_OFFSET);
    let has_space = builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
    let ok = builder.create_block();

    if lattice.active {
        let fail = builder.create_block();
        builder.ins().brif(has_space, ok, &[], fail, &[]);
        builder.seal_block(fail);
        builder.switch_to_block(fail);
        store_lattice_values(builder, helper_abi, frame_ptr, ctx_ptr, zero, lattice);
        builder.ins().jump(deopt_block, &[]);
    } else {
        builder.ins().brif(has_space, ok, &[], deopt_block, &[]);
    }

    builder.seal_block(ok);
    builder.switch_to_block(ok);
    let next = builder.ins().iadd_imm(len, 1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), next, frame_ptr, Y_LEN_OFFSET);
    adjust_native_stack_words(builder, frame_ptr, 2);
}

/// Adjust the native activation's BEAM-visible Y + saved-CP occupancy.
///
/// The compiler calls this only on validated frame transitions, so negative
/// deltas cannot underflow. General Allocate/Deallocate paths update the same
/// field in their shims; this helper keeps the inline and typed hot paths
/// equivalent without adding a call.
pub(super) fn adjust_native_stack_words(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    delta: i64,
) {
    let current = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, STACK_WORDS_OFFSET);
    let next = builder.ins().iadd_imm(current, delta);
    builder
        .ins()
        .store(MemFlagsData::trusted(), next, frame_ptr, STACK_WORDS_OFFSET);
}

pub(super) fn emit_inline_deallocate_one(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
) {
    let done = builder.create_block();
    let check = builder.create_block();
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let has_live = builder.ins().icmp_imm(IntCC::UnsignedGreaterThan, len, 0);
    builder.ins().brif(has_live, check, &[], done, &[]);

    builder.seal_block(check);
    builder.switch_to_block(check);
    let new_len = builder.ins().iadd_imm(len, -1);
    let y_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
    let offset = builder.ins().ishl_imm(new_len, 3);
    let slot = builder.ins().iadd(y_base, offset);
    let word = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let is_immediate = builder
        .ins()
        .icmp_imm(IntCC::UnsignedGreaterThan, tag, HEAP_TAG_MAX as i64);
    let fast = builder.create_block();
    let slow = builder.create_block();
    builder.ins().brif(is_immediate, fast, &[], slow, &[]);

    builder.seal_block(fast);
    builder.switch_to_block(fast);
    let nil = builder.ins().iconst(I64, NIL_WORD as i64);
    builder.ins().store(MemFlagsData::trusted(), nil, slot, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, Y_LEN_OFFSET);
    adjust_native_stack_words(builder, frame_ptr, -2);
    builder.ins().jump(done, &[]);

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    let one = builder.ins().iconst(I64, 1);
    call_helper!(
        builder,
        helper_abi,
        NativeHelper::Deallocate,
        frame_ptr,
        ctx_ptr,
        one,
        zero,
        zero
    );
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

pub(super) fn emit_inline_move_x_y_immediate(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    src_x: usize,
    dst_y: usize,
    lattice: &UnboxedLattice,
) {
    let done = builder.create_block();
    let in_bounds_block = builder.create_block();
    let y_len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_LEN_OFFSET);
    let in_bounds = builder
        .ins()
        .icmp_imm(IntCC::UnsignedGreaterThan, y_len, dst_y as i64);
    builder
        .ins()
        .brif(in_bounds, in_bounds_block, &[], done, &[]);

    builder.seal_block(in_bounds_block);
    builder.switch_to_block(in_bounds_block);
    let y_base = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, Y_REGS_OFFSET);
    let slot_index = builder.ins().iadd_imm(y_len, -1 - dst_y as i64);
    let offset = builder.ins().ishl_imm(slot_index, 3);
    let y_slot = builder.ins().iadd(y_base, offset);
    let old_word = builder.ins().load(I64, MemFlagsData::trusted(), y_slot, 0);
    let old_tag = builder.ins().band_imm(old_word, TAG_MASK as i64);
    let old_immediate =
        builder
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, old_tag, HEAP_TAG_MAX as i64);

    let old_ok = builder.create_block();
    let slow = builder.create_block();
    builder.ins().brif(old_immediate, old_ok, &[], slow, &[]);

    builder.seal_block(old_ok);
    builder.switch_to_block(old_ok);
    if let Some(&raw) = lattice.vals.get(&src_x) {
        let high_check = builder.create_block();
        let fast = builder.create_block();
        let low_ok = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, raw, FIXNUM_MIN);
        builder.ins().brif(low_ok, high_check, &[], slow, &[]);

        builder.seal_block(high_check);
        builder.switch_to_block(high_check);
        let high_ok = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, raw, FIXNUM_MAX);
        builder.ins().brif(high_ok, fast, &[], slow, &[]);

        builder.seal_block(fast);
        builder.switch_to_block(fast);
        let shifted = builder.ins().ishl_imm(raw, TAG_SHIFT as i64);
        let tagged = builder.ins().bor_imm(shifted, SMALL_TAG as i64);
        builder
            .ins()
            .store(MemFlagsData::trusted(), tagged, y_slot, 0);
        builder.ins().jump(done, &[]);
    } else {
        let x_base = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), frame_ptr, X_REGS_OFFSET);
        let src_word = builder
            .ins()
            .load(I64, MemFlagsData::trusted(), x_base, (src_x * 8) as i32);
        let src_tag = builder.ins().band_imm(src_word, TAG_MASK as i64);
        let src_immediate =
            builder
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, src_tag, HEAP_TAG_MAX as i64);
        let fast = builder.create_block();
        builder.ins().brif(src_immediate, fast, &[], slow, &[]);

        builder.seal_block(fast);
        builder.switch_to_block(fast);
        builder
            .ins()
            .store(MemFlagsData::trusted(), src_word, y_slot, 0);
        builder.ins().jump(done, &[]);
    }

    builder.seal_block(slow);
    builder.switch_to_block(slow);
    if let Some(&raw) = lattice.vals.get(&src_x) {
        emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, raw, src_x);
    }
    emit_move_x_y_shim(builder, helper_abi, frame_ptr, ctx_ptr, zero, src_x, dst_y);
    builder.ins().jump(done, &[]);

    builder.seal_block(done);
    builder.switch_to_block(done);
}

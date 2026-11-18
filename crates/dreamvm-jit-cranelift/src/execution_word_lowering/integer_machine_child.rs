//! One context-bound foreign integer entry, with no Rust callback or owner.
use super::*;
use crate::execution_word_lowering::entry_adapter::{
    CodePrefix, FramePrefix, MachineChildReceipt, MachineChildTarget,
};
use core::mem::offset_of;

fn load(builder: &mut FunctionBuilder<'_>, base: Value, offset: usize) -> Value {
    builder
        .ins()
        .load(I64, MemFlagsData::new(), base, offset as i32)
}
fn store(builder: &mut FunctionBuilder<'_>, base: Value, offset: usize, value: Value) -> Inst {
    builder
        .ins()
        .store(MemFlagsData::new(), value, base, offset as i32)
}
fn guard(
    builder: &mut FunctionBuilder<'_>,
    condition: Value,
    refused: Block,
    variables: &Variables,
) {
    let accepted = builder.create_block();
    builder.ins().brif(condition, accepted, &[], refused, &[]);
    // This private arm has its only predecessor. Seal it before reading
    // caller variables so each guard forwards the original SSA values to
    // the shared unpaid fallback instead of introducing forwarding phis.
    builder.seal_block(accepted);
    switch_to_block(builder, accepted, variables);
}
fn present(builder: &mut FunctionBuilder<'_>, value: Value, refused: Block, variables: &Variables) {
    let condition = builder.ins().icmp_imm(IntCC::NotEqual, value, 0);
    guard(builder, condition, refused, variables);
}
fn equal_constant(
    builder: &mut FunctionBuilder<'_>,
    value: Value,
    expected: i64,
    refused: Block,
    variables: &Variables,
) {
    let condition = builder.ins().icmp_imm(IntCC::Equal, value, expected);
    guard(builder, condition, refused, variables);
}

#[allow(
    clippy::too_many_arguments,
    reason = "keep the original source, successor, reload and caller state explicit at child entry"
)]
pub(super) fn emit(
    builder: &mut FunctionBuilder<'_>,
    site: Site,
    successor: Site,
    arity: u32,
    reload: Block,
    variables: &Variables,
    inputs: Inputs,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
) -> Result<(), RecursiveCallPublicationError> {
    if !variables.tagged_words || !(1..=2).contains(&arity) {
        return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
    }
    let fallback = exit_block(builder, site, IntegerBodyExit::Deopt, pending)?;
    let target = load(builder, inputs.code_context, offset_of!(CodePrefix, target));
    present(builder, target, fallback, variables);
    let child = load(
        builder,
        inputs.frame_context,
        offset_of!(FramePrefix, child),
    );
    let receipt = load(
        builder,
        inputs.frame_context,
        offset_of!(FramePrefix, receipt),
    );
    present(builder, child, fallback, variables);
    present(builder, receipt, fallback, variables);
    let entered = load(builder, receipt, offset_of!(MachineChildReceipt, entered));
    equal_constant(builder, entered, 0, fallback, variables);
    let kind = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, kind),
    );
    equal_constant(builder, kind, 1, fallback, variables);
    let source = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, source),
    );
    equal_constant(
        builder,
        source,
        selector_for(site.source.offset.index())?,
        fallback,
        variables,
    );
    let after = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, successor),
    );
    equal_constant(
        builder,
        after,
        selector_for(successor.source.offset.index())?,
        fallback,
        variables,
    );
    let epoch = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, epoch),
    );
    let observed = builder.ins().icmp(IntCC::Equal, epoch, inputs.observed);
    guard(builder, observed, fallback, variables);
    let current = builder
        .ins()
        .atomic_load(I64, MemFlagsData::new(), inputs.interrupt);
    let current = builder.ins().icmp(IntCC::Equal, current, epoch);
    guard(builder, current, fallback, variables);
    let callee_epoch = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, callee_epoch),
    );
    let callee_interrupt = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, callee_interrupt),
    );
    present(builder, callee_interrupt, fallback, variables);
    let callee_current = builder
        .ins()
        .atomic_load(I64, MemFlagsData::new(), callee_interrupt);
    let callee_current = builder
        .ins()
        .icmp(IntCC::Equal, callee_current, callee_epoch);
    guard(builder, callee_current, fallback, variables);
    let body = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, body),
    );
    let code = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, code),
    );
    let view = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, view),
    );
    present(builder, body, fallback, variables);
    present(builder, code, fallback, variables);
    present(builder, view, fallback, variables);
    let nested = load(builder, code, offset_of!(CodePrefix, target));
    equal_constant(builder, nested, 0, fallback, variables);
    let debit = load(
        builder,
        target,
        offset_of!(MachineChildTarget<'static>, debit),
    );
    present(builder, debit, fallback, variables);
    let bounded =
        builder
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, debit, i64::from(i32::MAX));
    guard(builder, bounded, fallback, variables);
    let remaining = builder.use_var(variables.reductions);
    let budget = builder
        .ins()
        .icmp(IntCC::SignedGreaterThan, remaining, debit);
    guard(builder, budget, fallback, variables);
    let child_capacity = load(builder, child, offset_of!(FramePrefix, parent_capacity));
    let bounded = builder.ins().icmp_imm(
        IntCC::UnsignedLessThanOrEqual,
        child_capacity,
        MAX_CONTINUATION_RECORDS,
    );
    guard(builder, bounded, fallback, variables);
    let child_x = load(builder, child, offset_of!(FramePrefix, x));
    let child_y = load(builder, child, offset_of!(FramePrefix, y));
    let child_parents = load(builder, child, offset_of!(FramePrefix, parents));
    let child_metadata = load(builder, child, offset_of!(FramePrefix, metadata));
    present(builder, child_x, fallback, variables);
    present(builder, child_y, fallback, variables);
    present(builder, child_metadata, fallback, variables);
    let separate_x = builder.ins().icmp(IntCC::NotEqual, child_x, inputs.x);
    guard(builder, separate_x, fallback, variables);
    let separate_y = builder.ins().icmp(IntCC::NotEqual, child_y, inputs.y);
    guard(builder, separate_y, fallback, variables);
    let separate_metadata = builder
        .ins()
        .icmp(IntCC::NotEqual, child_metadata, inputs.metadata);
    guard(builder, separate_metadata, fallback, variables);

    // All refusal edges precede the single original CallExt debit. The same
    // original epoch load and predicted post-debit budget qualify its poll.
    let remaining = builder.ins().isub(remaining, debit);
    builder.def_var(variables.reductions, remaining);
    let nil = builder.ins().iconst(I64, NIL_WORD as i64);
    let non_value = dreamvm_term::execution_word_proof();
    let non_value = builder
        .ins()
        .iconst(I64, non_value.execution_bits(non_value.non_value()) as i64);
    for (index, &x_var) in variables.x.iter().enumerate().take(INTEGER_RUNNING_X_WORDS) {
        let word = if index < arity as usize {
            builder.use_var(x_var)
        } else {
            nil
        };
        store(builder, child_x, index * 8, word);
        store(builder, inputs.x, index * 8, nil);
    }
    for (index, &y_var) in variables.y.iter().enumerate().take(INTEGER_CURRENT_Y_WORDS) {
        store(builder, child_y, index * 8, non_value);
        if !successor.initialized.contains(Register::Y(index as u16))
            || index >= successor.y_words as usize
        {
            store(builder, inputs.y, index * 8, nil);
        } else {
            let value = builder.use_var(y_var);
            store(builder, inputs.y, index * 8, value);
        }
    }
    let source = builder
        .ins()
        .iconst(I64, selector_for(site.source.offset.index())?);
    let parent_count = builder.use_var(variables.parent_count);
    for (offset, value) in [
        (0, remaining),
        (8, inputs.observed),
        (16, source),
        (24, parent_count),
    ] {
        store(builder, inputs.metadata, offset, value);
    }
    let zero = builder.ins().iconst(I64, 0);
    for (offset, value) in [
        (offset_of!(FramePrefix, reductions), remaining),
        (offset_of!(FramePrefix, observed_interrupt), callee_epoch),
        (offset_of!(FramePrefix, resume), zero),
        (offset_of!(FramePrefix, parent_count), zero),
    ] {
        store(builder, child, offset, value);
    }
    for (offset, value) in [(0, remaining), (8, callee_epoch), (16, zero), (24, zero)] {
        store(builder, child_metadata, offset, value);
    }
    store(
        builder,
        receipt,
        offset_of!(MachineChildReceipt, view),
        view,
    );
    let mut signature = cranelift_codegen::ir::Signature::new(CallConv::SystemV);
    signature.params.extend([AbiParam::new(I64); 13]);
    signature.returns.push(AbiParam::new(I32));
    let signature = builder.import_signature(signature);
    let entered = builder.ins().iconst(I64, 1);
    store(
        builder,
        receipt,
        offset_of!(MachineChildReceipt, entered),
        entered,
    );
    // The binder qualifies these immutable prefixes once. Feed the same body
    // inputs the public adapter would load, using the values already in hand.
    let arguments = [
        child_x,
        child_y,
        child_parents,
        child_capacity,
        child_metadata,
        remaining,
        callee_epoch,
        callee_interrupt,
        zero,
        zero,
        inputs.runtime_context,
        code,
        child,
    ];
    let call = builder.ins().call_indirect(signature, body, &arguments);
    let status = builder.inst_results(call)[0];
    let scalar_status = builder.ins().uextend(I64, status);
    store(
        builder,
        receipt,
        offset_of!(MachineChildReceipt, status),
        scalar_status,
    );
    let child_remaining = load(builder, child_metadata, 0);
    builder.def_var(variables.reductions, child_remaining);
    let returned = builder.ins().icmp_imm(IntCC::Equal, status, 0);
    let success = builder.create_block();
    let escape = builder.create_block();
    builder.ins().brif(returned, success, &[], escape, &[]);
    switch_to_block(builder, escape, variables);
    // Preserve the stopped child metadata and top binding. Only the caller's
    // scalar remaining budget changes before every machine frame unwinds.
    store(builder, inputs.metadata, 0, child_remaining);
    builder.ins().return_(&[status]);
    switch_to_block(builder, success, variables);
    let result = load(builder, child_x, 0);
    store(builder, inputs.x, 0, result);
    store(builder, inputs.metadata, 0, child_remaining);
    // The original successor reload consumes these canonical stores. There
    // is no second, manually threaded set of result or budget SSA values.
    store(
        builder,
        receipt,
        offset_of!(MachineChildReceipt, entered),
        zero,
    );
    builder.ins().jump(reload, &[]);
    Ok(())
}

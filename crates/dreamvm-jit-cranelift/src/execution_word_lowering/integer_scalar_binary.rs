//! The one scoped scalar binary callback shape in an integer body.
//!
//! This draft carries its actual instructions into the independent body audit.
//! It does not authorize invocation or reconstruct Rust pointers.
use super::*;
use crate::execution_word_lowering::entry_adapter::{CodePrefix, ScalarBinaryTarget};
use core::mem::offset_of;

pub(crate) struct Emission {
    pub(crate) row: dreamvm_interp::NativeScalarBinarySite,
    pub(crate) target_load: Inst,
    pub(crate) target_guard: Inst,
    pub(crate) callback_load: Inst,
    pub(crate) context_load: Inst,
    pub(crate) scratch_load: Inst,
    pub(crate) valid_guard: Inst,
    pub(crate) call: Inst,
    pub(crate) status_branches: [Inst; 3],
    pub(crate) success: Block,
    pub(crate) mismatch: Block,
    pub(crate) fallback: Block,
    pub(crate) incident: Block,
    pub(crate) input: Value,
    pub(crate) source_x: [Value; INTEGER_RUNNING_X_WORDS],
    pub(crate) successor_x: Option<[Value; INTEGER_RUNNING_X_WORDS]>,
    pub(crate) failure_x: Option<[Value; INTEGER_RUNNING_X_WORDS]>,
    pub(crate) mismatch_jump: Inst,
    pub(crate) results: Vec<(Register, Inst, Value)>,
    pub(crate) success_jump: Inst,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit(
    builder: &mut FunctionBuilder<'_>,
    site: Site,
    row: dreamvm_interp::NativeScalarBinarySite,
    successor: Block,
    failure: Option<Block>,
    inputs: Inputs,
    variables: &Variables,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
    ordinal: usize,
) -> Result<Emission, RecursiveCallPublicationError> {
    let fallback = exit_block(builder, site, IntegerBodyExit::Deopt, pending)?;
    let incident = exit_block(builder, site, IntegerBodyExit::Incident, pending)?;
    let target = builder.ins().load(
        I64,
        MemFlagsData::new(),
        inputs.code_context,
        offset_of!(CodePrefix, scalar_binary_target) as i32,
    );
    let target_load = builder.func.dfg.value_def(target).unwrap_inst();
    let present = builder.ins().icmp_imm(IntCC::NotEqual, target, 0);
    let target_block = builder.create_block();
    let target_guard = builder
        .ins()
        .brif(present, target_block, &[], fallback, &[]);
    switch_to_block(builder, target_block, variables);
    let load = |builder: &mut FunctionBuilder<'_>, offset: usize| {
        let value = builder
            .ins()
            .load(I64, MemFlagsData::new(), target, offset as i32);
        (value, builder.func.dfg.value_def(value).unwrap_inst())
    };
    let (callback, callback_load) = load(builder, offset_of!(ScalarBinaryTarget, callback));
    let (context, context_load) = load(builder, offset_of!(ScalarBinaryTarget, context));
    let (scratch, scratch_load) = load(builder, offset_of!(ScalarBinaryTarget, scratch));
    let mut valid = builder.ins().icmp_imm(IntCC::NotEqual, callback, 0);
    for value in [context, scratch] {
        let nonnull = builder.ins().icmp_imm(IntCC::NotEqual, value, 0);
        valid = builder.ins().band(valid, nonnull);
    }
    let call_block = builder.create_block();
    let valid_guard = builder.ins().brif(valid, call_block, &[], incident, &[]);
    switch_to_block(builder, call_block, variables);
    let source_x = std::array::from_fn(|index| builder.use_var(variables.x[index]));
    let input = source_x[usize::from(row.source_x())];
    let ordinal = builder.ins().iconst(
        I64,
        i64::try_from(ordinal).map_err(|_| RecursiveCallPublicationError::Offset)?,
    );
    let mut signature = cranelift_codegen::ir::Signature::new(CallConv::SystemV);
    signature.params.extend([AbiParam::new(I64); 4]);
    signature.returns.push(AbiParam::new(I32));
    let signature = builder.import_signature(signature);
    let call =
        builder
            .ins()
            .call_indirect(signature, callback, &[context, ordinal, input, scratch]);
    let status = builder.inst_results(call)[0];
    let success = builder.create_block();
    let non_success = builder.create_block();
    let succeeded = builder.ins().icmp_imm(IntCC::Equal, status, 0);
    let success_branch = builder
        .ins()
        .brif(succeeded, success, &[], non_success, &[]);
    switch_to_block(builder, non_success, variables);
    let mismatch = builder.create_block();
    let not_mismatch = builder.create_block();
    let matched_failure = builder.ins().icmp_imm(IntCC::Equal, status, 1);
    let mismatch_branch = builder
        .ins()
        .brif(matched_failure, mismatch, &[], not_mismatch, &[]);
    switch_to_block(builder, mismatch, variables);
    let mismatch_jump = builder.ins().jump(failure.unwrap_or(incident), &[]);
    switch_to_block(builder, not_mismatch, variables);
    let before = builder.ins().icmp_imm(IntCC::Equal, status, 2);
    let before_branch = builder.ins().brif(before, fallback, &[], incident, &[]);
    switch_to_block(builder, success, variables);
    let mut results = Vec::new();
    results
        .try_reserve_exact(row.destinations().len().saturating_sub(1))
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    let first = *row
        .destinations()
        .first()
        .ok_or(RecursiveCallPublicationError::Semantic)?;
    builder.def_var(register_variable(variables, first)?, input);
    for (index, &destination) in row.destinations().iter().skip(1).enumerate() {
        let value = builder
            .ins()
            .load(I64, MemFlagsData::new(), scratch, (index * 8) as i32);
        let load = builder.func.dfg.value_def(value).unwrap_inst();
        builder.def_var(register_variable(variables, destination)?, value);
        results.push((destination, load, value));
    }
    let success_jump = builder.ins().jump(successor, &[]);
    Ok(Emission {
        row,
        target_load,
        target_guard,
        callback_load,
        context_load,
        scratch_load,
        valid_guard,
        call,
        status_branches: [success_branch, mismatch_branch, before_branch],
        success,
        mismatch,
        fallback,
        incident,
        input,
        source_x,
        successor_x: None,
        failure_x: None,
        mismatch_jump,
        results,
        success_jump,
    })
}

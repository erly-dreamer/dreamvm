//! Inactive generated clause CFG over exact canonical operation obligations.
//!
//! No word bank, product entry, helper address or execution authority is minted.
//! A future scoped runtime consumer must own pending requests and every debit.

use cranelift_codegen::{
    Context,
    ir::{
        AbiParam, Inst, InstBuilder, Signature,
        types::{I32, I64},
    },
    isa::CallConv,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};
use dreamvm_interp::{CostModel, StandardCost};
use dreamvm_ir::{DreamModule, FunctionIr};
use dreamvm_native_statepoint::{
    TermControlFlow, TermControlOperation, TermControlPlan, TermControlRejection,
    prepare_term_control_plan,
};

/// Actual helper call emitted for one source-bound operation.
pub(crate) struct TermControlCall {
    pub(crate) ordinal: u32,
    pub(crate) call: Inst,
    pub(crate) debit: u32,
    pub(crate) poll: u32,
}

/// The original source plan and generated control remain owned together.
pub(crate) struct TermControlDraft {
    pub(crate) plan: TermControlPlan,
    pub(crate) context: Context,
    pub(crate) calls: Vec<TermControlCall>,
}

impl TermControlDraft {
    /// Requalify actual emitted helper arguments against the original source.
    /// Must run before codegen rewrites the original CLIF values/instructions.
    pub(crate) fn verify_operation_receipts(
        &self,
        module: &DreamModule,
    ) -> Result<(), TermControlRejection> {
        use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
        let binding = self
            .plan
            .execution()
            .bind(module)
            .map_err(|_| TermControlRejection::Semantic)?;
        let operation_count = self
            .plan
            .sites()
            .iter()
            .filter(|site| matches!(site.flow, TermControlFlow::Operation { .. }))
            .count();
        if self.calls.len() != operation_count {
            return Err(TermControlRejection::Semantic);
        }
        let function = &self.context.func;
        let entry = function
            .layout
            .entry_block()
            .ok_or(TermControlRejection::Semantic)?;
        let parameters = function.dfg.block_params(entry);
        if parameters.len() != 5 || function.signature.call_conv != CallConv::SystemV {
            return Err(TermControlRejection::Semantic);
        }
        let actual_calls = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .filter(|inst| function.dfg.insts[*inst].opcode() == Opcode::CallIndirect)
            .count();
        if actual_calls != self.calls.len() {
            return Err(TermControlRejection::Semantic);
        }
        let constant = |value| match function.dfg.value_def(value) {
            ValueDef::Result(inst, _) => match function.dfg.insts[inst] {
                InstructionData::UnaryImm {
                    imm,
                    opcode: Opcode::Iconst,
                } => Some(imm.bits()),
                _ => None,
            },
            _ => None,
        };
        for (receipt, (ordinal, site)) in self.calls.iter().zip(
            self.plan
                .sites()
                .iter()
                .enumerate()
                .filter(|(_, site)| matches!(site.flow, TermControlFlow::Operation { .. })),
        ) {
            let instruction = binding
                .resolve_instruction(site.source)
                .ok_or(TermControlRejection::Semantic)?;
            if receipt.ordinal as usize != ordinal
                || receipt.debit != StandardCost::cost(instruction)
                || receipt.debit != site.opcode_debit
                || receipt.poll != u32::from(site.poll_before_operation)
                || function.dfg.insts[receipt.call].opcode() != Opcode::CallIndirect
            {
                return Err(TermControlRejection::Semantic);
            }
            let InstructionData::CallIndirect { sig_ref, .. } = function.dfg.insts[receipt.call]
            else {
                return Err(TermControlRejection::Semantic);
            };
            let signature = &function.dfg.signatures[sig_ref];
            if signature.call_conv != CallConv::SystemV
                || signature.params.len() != 6
                || signature.params[..3]
                    .iter()
                    .any(|param| param != &AbiParam::new(I64))
                || signature.params[3..]
                    .iter()
                    .any(|param| param != &AbiParam::new(I32))
                || signature.returns.as_slice() != [AbiParam::new(I32)]
            {
                return Err(TermControlRejection::Semantic);
            }
            let args = function.dfg.inst_args(receipt.call);
            // First operand is the helper address, then three original handles.
            if args.len() != 7
                || args[..4] != [parameters[3], parameters[0], parameters[1], parameters[2]]
                || constant(args[4]) != Some(ordinal as i64)
                || constant(args[5]) != Some(i64::from(receipt.debit))
                || constant(args[6]) != Some(i64::from(receipt.poll))
            {
                return Err(TermControlRejection::Semantic);
            }
        }
        Ok(())
    }
}

// Private draft protocol, not persistent product or integer exit vocabulary.
const HELPER_SUCCESS: u32 = 0;
const HELPER_FAILURE: u32 = 1;
const HELPER_PENDING: u32 = 2;
const HELPER_TERMINAL: u32 = 3;
// A completed map point may retain the original opcode and advanced holder.
const HELPER_REPEAT_ORIGINAL_OPCODE: u32 = 4;
const BODY_RETURN: i64 = 0;
const BODY_PENDING: i64 = 1;
const BODY_TERMINAL: i64 = 2;
const BODY_PROTOCOL_FAILURE: i64 = 3;
const BODY_DEOPT: i64 = 4;

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;

    #[test]
    fn actual_term_control_fixture_emits_source_bound_helper_calls_and_branches() {
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("map_ops_test"))
            .expect("committed pinned BEAM fixture");
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module = lower(&representation, &bifs).expect("real fixture lowering");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 2
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "term_control")
            })
            .expect("real combined clause function");
        let mut draft =
            lower_term_control(&module, function).expect("actual tuple/map CFG admission");
        draft
            .verify_operation_receipts(&module)
            .expect("actual original source/debit/poll join");
        cranelift_codegen::verify_function(
            &draft.context.func,
            &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
        )
        .expect("actual generated CFG verifies");
        assert!(draft.plan.sites().iter().any(|site| matches!(
            site.flow,
            TermControlFlow::Operation {
                operation: TermControlOperation::MapLookup,
                ..
            }
        )));
        assert!(draft.plan.sites().iter().any(|site| matches!(
            site.flow,
            TermControlFlow::Operation {
                operation: TermControlOperation::MapUpdate,
                ..
            }
        )));
        for call in &draft.calls {
            assert!(matches!(
                draft.plan.sites()[call.ordinal as usize].flow,
                TermControlFlow::Operation { .. }
            ));
            assert_eq!(
                draft.context.func.dfg.insts[call.call].opcode(),
                cranelift_codegen::ir::Opcode::CallIndirect
            );
        }
        // Changing a real emitted debit while retaining the source receipt is refused.
        use cranelift_codegen::ir::{InstructionData, ValueDef};
        let debit_value = draft.context.func.dfg.inst_args(draft.calls[0].call)[5];
        let ValueDef::Result(debit_instruction, _) = draft.context.func.dfg.value_def(debit_value)
        else {
            panic!("actual constant debit operand");
        };
        let InstructionData::UnaryImm { imm, .. } =
            &mut draft.context.func.dfg.insts[debit_instruction]
        else {
            panic!("actual emitted debit constant");
        };
        *imm = cranelift_codegen::ir::immediates::Imm64::new(7);
        assert_eq!(
            draft.verify_operation_receipts(&module),
            Err(TermControlRejection::Semantic)
        );
    }
}

/// Emit real clause branches from the original reachable source CFG.
///
/// Private body inputs are the scoped runtime, code and frame handles, the
/// original runtime-installed helper address and a source-directory ordinal.
/// Helper arguments contain only those handles and the exact operation site.
/// No generated termword load or store is emitted.
pub(crate) fn lower_term_control(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<TermControlDraft, TermControlRejection> {
    let plan = prepare_term_control_plan(module, function)?;
    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    context.func.signature.params.push(AbiParam::new(I32));
    context.func.signature.returns.push(AbiParam::new(I32));
    let mut helper = Signature::new(CallConv::SystemV);
    helper.params.extend([AbiParam::new(I64); 3]);
    helper.params.extend([AbiParam::new(I32); 3]);
    helper.returns.push(AbiParam::new(I32));
    let helper = context.func.import_signature(helper);
    let mut calls = Vec::new();
    calls
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TermControlRejection::Storage)?;
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let returned = builder.create_block();
    let pending = builder.create_block();
    let terminal = builder.create_block();
    let invalid = builder.create_block();
    let deopt = builder.create_block();
    let mut blocks = Vec::new();
    blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TermControlRejection::Storage)?;
    for _ in plan.sites() {
        blocks.push(builder.create_block());
    }
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let runtime = builder.block_params(entry)[0];
    let code = builder.block_params(entry)[1];
    let frame = builder.block_params(entry)[2];
    let helper_address = builder.block_params(entry)[3];
    let selector = builder.block_params(entry)[4];
    let mut dispatch = Switch::new();
    for (ordinal, block) in blocks.iter().enumerate() {
        dispatch.set_entry(ordinal as u128, *block);
    }
    dispatch.emit(&mut builder, selector, invalid);
    for (ordinal, site) in plan.sites().iter().enumerate() {
        builder.switch_to_block(blocks[ordinal]);
        match site.flow {
            TermControlFlow::Direct(target) => {
                builder.ins().jump(blocks[target as usize], &[]);
            }
            TermControlFlow::Operation {
                operation,
                success,
                failure,
            } => {
                let site_value = builder.ins().iconst(I32, ordinal as i64);
                let instruction = module
                    .instructions
                    .get(site.source.offset.index())
                    .ok_or(TermControlRejection::Semantic)?;
                let debit = StandardCost::cost(instruction);
                if debit != site.opcode_debit || !site.poll_before_operation {
                    return Err(TermControlRejection::Semantic);
                }
                // The original Return has the required epoch/fuel boundary.
                // Every primitive also qualifies fresh epoch before any effects.
                let poll = 1u32;
                let debit_value = builder.ins().iconst(I32, i64::from(debit));
                let poll_value = builder.ins().iconst(I32, i64::from(poll));
                let call = builder.ins().call_indirect(
                    helper,
                    helper_address,
                    &[runtime, code, frame, site_value, debit_value, poll_value],
                );
                calls.push(TermControlCall {
                    ordinal: ordinal as u32,
                    call,
                    debit,
                    poll,
                });
                let outcome = builder.inst_results(call)[0];
                let mut completion = Switch::new();
                completion.set_entry(
                    HELPER_SUCCESS.into(),
                    match success {
                        Some(target) => blocks[target as usize],
                        None if operation == TermControlOperation::Return => returned,
                        None => invalid,
                    },
                );
                completion.set_entry(
                    HELPER_FAILURE.into(),
                    failure.map_or(deopt, |target| blocks[target as usize]),
                );
                completion.set_entry(HELPER_PENDING.into(), pending);
                completion.set_entry(HELPER_TERMINAL.into(), terminal);
                completion.set_entry(
                    HELPER_REPEAT_ORIGINAL_OPCODE.into(),
                    if matches!(
                        operation,
                        TermControlOperation::MapLookup | TermControlOperation::MapUpdate
                    ) {
                        blocks[ordinal]
                    } else {
                        invalid
                    },
                );
                completion.emit(&mut builder, outcome, invalid);
            }
        }
    }
    for (block, exit) in [
        (returned, BODY_RETURN),
        (pending, BODY_PENDING),
        (terminal, BODY_TERMINAL),
        (invalid, BODY_PROTOCOL_FAILURE),
        (deopt, BODY_DEOPT),
    ] {
        builder.switch_to_block(block);
        let exit = builder.ins().iconst(I32, exit);
        builder.ins().return_(&[exit]);
    }
    builder.seal_all_blocks();
    builder.finalize();
    let draft = TermControlDraft {
        plan,
        context,
        calls,
    };
    draft.verify_operation_receipts(module)?;
    Ok(draft)
}

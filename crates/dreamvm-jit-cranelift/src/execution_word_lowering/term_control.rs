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
use dreamvm_ir::{DreamModule, FunctionIr};
use dreamvm_native_statepoint::{
    TermControlFlow, TermControlOperation, TermControlPlan, TermControlRejection,
    prepare_term_control_plan,
};

/// Actual helper call emitted for one source-bound operation.
pub(crate) struct TermControlCall {
    pub(crate) ordinal: u32,
    pub(crate) call: Inst,
}

/// The original source plan and generated control remain owned together.
pub(crate) struct TermControlDraft {
    pub(crate) plan: TermControlPlan,
    pub(crate) context: Context,
    pub(crate) calls: Vec<TermControlCall>,
}

// Private draft protocol, not persistent product or integer exit vocabulary.
const HELPER_SUCCESS: u32 = 0;
const HELPER_FAILURE: u32 = 1;
const HELPER_PENDING: u32 = 2;
const HELPER_TERMINAL: u32 = 3;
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
        let draft = lower_term_control(&module, function).expect("actual tuple/map CFG admission");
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
    helper.params.push(AbiParam::new(I32));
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
                let call = builder.ins().call_indirect(
                    helper,
                    helper_address,
                    &[runtime, code, frame, site_value],
                );
                calls.push(TermControlCall {
                    ordinal: ordinal as u32,
                    call,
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
    Ok(TermControlDraft {
        plan,
        context,
        calls,
    })
}

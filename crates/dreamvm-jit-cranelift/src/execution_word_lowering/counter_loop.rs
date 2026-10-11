//! Generated ABI 3.1 control loop for one exact counter update source plan.
//!
//! The loop owns only CFG and a scalar status. The original interpreter scope
//! performs the source-qualified frame and BIF operations through three typed
//! boundaries, while this body owns the hot self-tail backedge.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, FuncRef, Inst, InstBuilder, InstructionData, Opcode,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_native_code::AbiVersion;
use dreamvm_native_statepoint::{CounterLoopPlan, CounterLoopRejection};

pub(crate) const BODY_CONTINUE: i64 = 0;
pub(crate) const BODY_STOP: i64 = 1;
pub(crate) const BODY_PROTOCOL_FAILURE: i64 = 2;

const OP_PREPARE_ITERATION: i64 = 0;
const OP_COUNTER_CALL: i64 = 1;
const OP_FINISH_ITERATION: i64 = 2;

#[derive(Clone, Copy)]
struct CounterLoopCall {
    operation: i64,
    call: Inst,
    branch: Inst,
    continuation: Block,
}

/// Original sealed source plan and one generated loop body.
pub(crate) struct CounterLoopDraft {
    plan: CounterLoopPlan,
    context: Context,
    calls: [CounterLoopCall; 3],
    counter_block: Block,
    finish_block: Block,
    exit_block: Block,
    direct_thunk: Option<FuncRef>,
}

impl CounterLoopDraft {
    pub(crate) fn plan(&self) -> &CounterLoopPlan {
        &self.plan
    }

    fn verify_sealed_receipts(&self) -> Result<(), CounterLoopRejection> {
        use cranelift_codegen::ir::ValueDef;

        let function = &self.context.func;
        let entry = function
            .layout
            .entry_block()
            .ok_or(CounterLoopRejection::Semantic)?;
        let parameters = function.dfg.block_params(entry);
        if parameters.len() != 4
            || function.signature.call_conv != CallConv::SystemV
            || function.signature.params != [AbiParam::new(I64); 4]
            || function.signature.returns != [AbiParam::new(I32)]
        {
            return Err(CounterLoopRejection::Semantic);
        }

        let actual_calls: Vec<_> = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .filter(|inst| {
                matches!(
                    function.dfg.insts[*inst].opcode(),
                    Opcode::CallIndirect | Opcode::Call
                )
            })
            .collect();
        if actual_calls.len() != self.calls.len() {
            return Err(CounterLoopRejection::Semantic);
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
        for (index, receipt) in self.calls.iter().enumerate() {
            let expected_block = match index {
                0 => entry,
                1 => self.counter_block,
                2 => self.finish_block,
                _ => return Err(CounterLoopRejection::Semantic),
            };
            let expected_opcode = if self.direct_thunk.is_some() {
                Opcode::Call
            } else {
                Opcode::CallIndirect
            };
            if receipt.operation != index as i64
                || function.layout.inst_block(receipt.call) != Some(expected_block)
                || function.dfg.insts[receipt.call].opcode() != expected_opcode
                || function.layout.inst_block(receipt.branch) != Some(expected_block)
            {
                return Err(CounterLoopRejection::Semantic);
            }
            let signature = match (self.direct_thunk, &function.dfg.insts[receipt.call]) {
                (None, InstructionData::CallIndirect { sig_ref, .. }) => {
                    &function.dfg.signatures[*sig_ref]
                }
                (Some(expected), InstructionData::Call { func_ref, .. })
                    if expected == *func_ref =>
                {
                    &function.dfg.signatures[function.dfg.ext_funcs[*func_ref].signature]
                }
                _ => return Err(CounterLoopRejection::Semantic),
            };
            let pointer_parameters = if self.direct_thunk.is_some() { 4 } else { 3 };
            if signature.call_conv != CallConv::SystemV
                || signature.params.len() != pointer_parameters + 1
                || signature.params[..pointer_parameters]
                    .iter()
                    .any(|param| param != &AbiParam::new(I64))
                || signature.params[pointer_parameters] != AbiParam::new(I32)
                || signature.returns.as_slice() != [AbiParam::new(I32)]
            {
                return Err(CounterLoopRejection::Semantic);
            }
            let args = function.dfg.inst_args(receipt.call);
            // CallIndirect includes its callee pointer in instruction inputs;
            // the direct-thunk rewrite turns that same first operand into the
            // thunk's first ordinary parameter.
            if args.len() != 5
                || args[..4] != [parameters[3], parameters[0], parameters[1], parameters[2]]
                || constant(args[4]) != Some(receipt.operation)
            {
                return Err(CounterLoopRejection::Semantic);
            }
            let status = function.dfg.inst_results(receipt.call)[0];
            let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[receipt.branch]
            else {
                return Err(CounterLoopRejection::Semantic);
            };
            let ValueDef::Result(compare, _) = function.dfg.value_def(*arg) else {
                return Err(CounterLoopRejection::Semantic);
            };
            let InstructionData::IntCompare {
                cond: IntCC::Equal, ..
            } = function.dfg.insts[compare]
            else {
                return Err(CounterLoopRejection::Semantic);
            };
            let compare_args = function.dfg.inst_args(compare);
            let target = blocks[0].block(&function.dfg.value_lists);
            let fallthrough = blocks[1].block(&function.dfg.value_lists);
            let expected_continue = if index == 0 {
                self.counter_block
            } else if index == 1 {
                self.finish_block
            } else {
                self.counter_block
            };
            if compare_args.len() != 2
                || compare_args[0] != status
                || constant(compare_args[1]) != Some(BODY_CONTINUE)
                || target != expected_continue
                || fallthrough != self.exit_block
                || receipt.continuation != expected_continue
            {
                return Err(CounterLoopRejection::Semantic);
            }
        }

        let backedge = function
            .layout
            .block_insts(self.finish_block)
            .find(|inst| *inst == self.calls[2].branch)
            .ok_or(CounterLoopRejection::Semantic)?;
        if function.layout.inst_block(backedge) != Some(self.finish_block) {
            return Err(CounterLoopRejection::Semantic);
        }
        let exit_param = function.dfg.block_params(self.exit_block);
        if exit_param.len() != 1 || function.dfg.value_type(exit_param[0]) != I32 {
            return Err(CounterLoopRejection::Semantic);
        }
        let exit_return = function
            .layout
            .block_insts(self.exit_block)
            .next_back()
            .ok_or(CounterLoopRejection::Semantic)?;
        if function.dfg.insts[exit_return].opcode() != Opcode::Return
            || function.dfg.inst_args(exit_return) != exit_param
        {
            return Err(CounterLoopRejection::Semantic);
        }
        let non_control = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .any(|inst| {
                matches!(
                    function.dfg.insts[inst].opcode(),
                    Opcode::Load | Opcode::Store | Opcode::AtomicRmw | Opcode::AtomicCas
                )
            });
        if non_control {
            return Err(CounterLoopRejection::Semantic);
        }
        Ok(())
    }
}

/// Emit one generated loop with a fixed prepare, BIF, finish protocol.
pub(crate) fn lower_counter_loop(
    plan: CounterLoopPlan,
) -> Result<CounterLoopDraft, CounterLoopRejection> {
    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    context.func.signature.returns.push(AbiParam::new(I32));

    let mut helper = cranelift_codegen::ir::Signature::new(CallConv::SystemV);
    helper.params.extend([AbiParam::new(I64); 3]);
    helper.params.push(AbiParam::new(I32));
    helper.returns.push(AbiParam::new(I32));
    let helper = context.func.import_signature(helper);

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let counter = builder.create_block();
    let finish = builder.create_block();
    let exit = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.append_block_param(exit, I32);
    builder.switch_to_block(entry);
    let parameters = builder.block_params(entry).to_vec();

    let mut calls = Vec::new();
    calls
        .try_reserve_exact(3)
        .map_err(|_| CounterLoopRejection::Storage)?;
    for (operation, current, next) in [
        (OP_PREPARE_ITERATION, entry, counter),
        (OP_COUNTER_CALL, counter, finish),
        (OP_FINISH_ITERATION, finish, counter),
    ] {
        builder.switch_to_block(current);
        let operation_value = builder.ins().iconst(I32, operation);
        let call = builder.ins().call_indirect(
            helper,
            parameters[3],
            &[
                parameters[0],
                parameters[1],
                parameters[2],
                operation_value,
            ],
        );
        let status = builder.inst_results(call)[0];
        let continue_loop = builder
            .ins()
            .icmp_imm(IntCC::Equal, status, BODY_CONTINUE);
        let branch = builder.ins().brif(
            continue_loop,
            next,
            &[],
            exit,
            &[BlockArg::Value(status)],
        );
        calls.push(CounterLoopCall {
            operation,
            call,
            branch,
            continuation: next,
        });
    }
    builder.switch_to_block(exit);
    let result = builder.block_params(exit)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();

    let calls: [CounterLoopCall; 3] = calls
        .try_into()
        .map_err(|_| CounterLoopRejection::Semantic)?;
    let draft = CounterLoopDraft {
        plan,
        context,
        calls,
        counter_block: counter,
        finish_block: finish,
        exit_block: exit,
        direct_thunk: None,
    };
    draft.verify_sealed_receipts()?;
    Ok(draft)
}

/// Emit the exact ABI 3.1 entry, generated loop body and operation thunk.
#[allow(
    clippy::result_large_err,
    reason = "retain the original source proof while creating the object"
)]
pub(crate) fn emit_prepared_counter_loop_definitions(
    object: &mut ObjectModule,
    mut draft: CounterLoopDraft,
    entry_name: &str,
    body_name: &str,
    thunk_name: &str,
) -> Result<CounterLoopPlan, CounterLoopEmissionError> {
    draft.verify_sealed_receipts()?;

    let mut thunk_context = object.make_context();
    thunk_context.func.signature.call_conv = CallConv::SystemV;
    thunk_context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    thunk_context.func.signature.params.push(AbiParam::new(I32));
    thunk_context.func.signature.returns.push(AbiParam::new(I32));
    let thunk = object.declare_function(thunk_name, Linkage::Local, &thunk_context.func.signature)?;
    let thunk_ref = object.declare_func_in_func(thunk, &mut draft.context.func);
    for receipt in &draft.calls {
        let InstructionData::CallIndirect { args, .. } = draft.context.func.dfg.insts[receipt.call]
        else {
            return Err(CounterLoopRejection::Semantic.into());
        };
        draft.context.func.dfg.insts[receipt.call] = InstructionData::Call {
            opcode: Opcode::Call,
            func_ref: thunk_ref,
            args,
        };
    }
    draft.direct_thunk = Some(thunk_ref);
    draft.verify_sealed_receipts()?;

    let body = object.declare_function(body_name, Linkage::Local, &draft.context.func.signature)?;
    let mut adapter = super::counter_loop_entry_adapter::emit_counter_loop_entry_adapter(
        object,
        body,
        entry_name,
        AbiVersion::new(3, 1),
    )?;

    let mut helper = cranelift_codegen::ir::Signature::new(CallConv::SystemV);
    helper.params.extend([AbiParam::new(I64); 3]);
    helper.params.push(AbiParam::new(I32));
    helper.returns.push(AbiParam::new(I32));
    let helper = thunk_context.func.import_signature(helper);
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut thunk_context.func, &mut frontend);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    let parameters: [cranelift_codegen::ir::Value; 5] = builder
        .block_params(block)
        .try_into()
        .map_err(|_| CounterLoopRejection::Semantic)?;
    let call = builder
        .ins()
        .call_indirect(helper, parameters[0], &parameters[1..]);
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    if thunk_context.func.dfg.inst_args(call) != parameters {
        return Err(CounterLoopRejection::Semantic.into());
    }

    object.define_function(thunk, &mut thunk_context)?;
    object.define_function(body, &mut draft.context)?;
    object.define_function(adapter.function, &mut adapter.context)?;
    Ok(draft.plan)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CounterLoopEmissionError {
    #[error(transparent)]
    Source(#[from] CounterLoopRejection),
    #[error(transparent)]
    Entry(#[from] super::counter_loop_entry_adapter::CounterLoopEntryAdapterError),
    #[error(transparent)]
    Module(#[from] ModuleError),
}

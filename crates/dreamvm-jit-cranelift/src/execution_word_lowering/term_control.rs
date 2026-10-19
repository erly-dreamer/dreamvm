//! Inactive generated clause CFG over exact canonical operation obligations.
//!
//! No word bank, product entry, helper address or execution authority is minted.
//! A future scoped runtime consumer must own pending requests and every debit.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::{
    Context,
    ir::{
        AbiParam, Block, FuncRef, Inst, InstBuilder, Signature,
        types::{I32, I64},
    },
    isa::CallConv,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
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
    branches: Vec<Inst>,
}

/// The original source plan and generated control remain owned together.
pub(crate) struct TermControlDraft {
    pub(crate) plan: TermControlPlan,
    pub(crate) context: Context,
    pub(crate) calls: Vec<TermControlCall>,
    source_blocks: Vec<Block>,
    exits: [Block; 8],
    direct_thunk: Option<FuncRef>,
    entry_branches: Vec<Inst>,
}

fn operation_branch_targets(
    plan: &TermControlPlan,
    ordinal: u32,
    ordinary: [Block; 9],
    source_blocks: &[Block],
) -> Result<Vec<(u32, Block)>, TermControlRejection> {
    let successors: Vec<u32> = plan.selection_successors(ordinal).collect();
    let count = ordinary
        .len()
        .checked_add(successors.len())
        .ok_or(TermControlRejection::Storage)?;
    let mut targets = Vec::new();
    targets
        .try_reserve_exact(count)
        .map_err(|_| TermControlRejection::Storage)?;
    targets.extend(
        ordinary
            .into_iter()
            .enumerate()
            .map(|(tag, block)| (tag as u32, block)),
    );
    for target in successors {
        let outcome = target
            .checked_add(9)
            .ok_or(TermControlRejection::Semantic)?;
        targets.push((
            outcome,
            *source_blocks
                .get(target as usize)
                .ok_or(TermControlRejection::Semantic)?,
        ));
    }
    Ok(targets)
}

impl TermControlDraft {
    pub(crate) fn plan(&self) -> &TermControlPlan {
        &self.plan
    }

    /// Requalify actual emitted helper arguments against the original source.
    /// Must run before codegen rewrites the original CLIF values/instructions.
    pub(crate) fn verify_operation_receipts(
        &self,
        module: &DreamModule,
    ) -> Result<(), TermControlRejection> {
        let binding = self
            .plan
            .execution()
            .bind(module)
            .map_err(|_| TermControlRejection::Semantic)?;
        for site in self.plan.sites() {
            if matches!(
                site.flow,
                TermControlFlow::Operation { .. } | TermControlFlow::BeforeInstructionEscape
            ) {
                let instruction = binding
                    .resolve_instruction(site.source)
                    .ok_or(TermControlRejection::Semantic)?;
                if if matches!(site.flow, TermControlFlow::BeforeInstructionEscape) {
                    site.opcode_debit != 0
                        || !matches!(instruction, dreamvm_ir::Instruction::CallOnly { .. })
                } else {
                    site.opcode_debit != StandardCost::cost(instruction)
                } {
                    return Err(TermControlRejection::Semantic);
                }
            }
        }
        self.verify_sealed_operation_receipts()
    }

    fn verify_sealed_operation_receipts(&self) -> Result<(), TermControlRejection> {
        use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
        let operation_count = self
            .plan
            .sites()
            .iter()
            .filter(|site| {
                matches!(
                    site.flow,
                    TermControlFlow::Operation { .. } | TermControlFlow::BeforeInstructionEscape
                )
            })
            .count();
        if self.calls.len() != operation_count
            || self.source_blocks.len() != self.plan.sites().len()
        {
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
        if self.entry_branches.len() != self.source_blocks.len() {
            return Err(TermControlRejection::Semantic);
        }
        for (ordinal, branch) in self.entry_branches.iter().enumerate() {
            let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[*branch] else {
                return Err(TermControlRejection::Semantic);
            };
            let ValueDef::Result(compare, _) = function.dfg.value_def(*arg) else {
                return Err(TermControlRejection::Semantic);
            };
            let InstructionData::IntCompare {
                cond: IntCC::Equal, ..
            } = function.dfg.insts[compare]
            else {
                return Err(TermControlRejection::Semantic);
            };
            let operands = function.dfg.inst_args(compare);
            let next = if ordinal + 1 == self.entry_branches.len() {
                self.exits[3]
            } else {
                function
                    .layout
                    .inst_block(self.entry_branches[ordinal + 1])
                    .ok_or(TermControlRejection::Semantic)?
            };
            if operands.len() != 2
                || operands[0] != parameters[4]
                || blocks[0].block(&function.dfg.value_lists) != self.source_blocks[ordinal]
                || blocks[1].block(&function.dfg.value_lists) != next
            {
                return Err(TermControlRejection::Semantic);
            }
            let ValueDef::Result(constant, _) = function.dfg.value_def(operands[1]) else {
                return Err(TermControlRejection::Semantic);
            };
            if !matches!(function.dfg.insts[constant], InstructionData::UnaryImm {
                opcode: Opcode::Iconst, imm } if imm.bits() == ordinal as i64)
            {
                return Err(TermControlRejection::Semantic);
            }
        }
        let actual_calls = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .filter(|inst| {
                matches!(
                    function.dfg.insts[*inst].opcode(),
                    Opcode::CallIndirect | Opcode::Call
                )
            })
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
        for (receipt, (ordinal, site)) in
            self.calls
                .iter()
                .zip(self.plan.sites().iter().enumerate().filter(|(_, site)| {
                    matches!(
                        site.flow,
                        TermControlFlow::Operation { .. }
                            | TermControlFlow::BeforeInstructionEscape
                    )
                }))
        {
            if receipt.ordinal as usize != ordinal
                || receipt.debit != site.opcode_debit
                || receipt.poll != u32::from(site.poll_before_operation)
                || function.dfg.insts[receipt.call].opcode()
                    != if self.direct_thunk.is_some() {
                        Opcode::Call
                    } else {
                        Opcode::CallIndirect
                    }
            {
                return Err(TermControlRejection::Semantic);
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
                _ => return Err(TermControlRejection::Semantic),
            };
            let pointer_parameters = if self.direct_thunk.is_some() { 4 } else { 3 };
            if signature.call_conv != CallConv::SystemV
                || signature.params.len() != pointer_parameters + 3
                || signature.params[..pointer_parameters]
                    .iter()
                    .any(|param| param != &AbiParam::new(I64))
                || signature.params[pointer_parameters..]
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
            let (operation, success, failure) = match site.flow {
                TermControlFlow::Operation {
                    operation,
                    success,
                    failure,
                } => (Some(operation), success, failure),
                TermControlFlow::BeforeInstructionEscape => (None, None, None),
                TermControlFlow::Direct(_) => return Err(TermControlRejection::Semantic),
            };
            if function.layout.inst_block(receipt.call) != Some(self.source_blocks[ordinal])
                || function.layout.inst_block(receipt.branches[0])
                    != Some(self.source_blocks[ordinal])
            {
                return Err(TermControlRejection::Semantic);
            }
            let targets = [
                self.plan.read_span(ordinal as u32).map_or_else(
                    || {
                        success.map_or(
                            if operation == Some(TermControlOperation::Return) {
                                self.exits[0]
                            } else {
                                self.exits[3]
                            },
                            |target| self.source_blocks[target as usize],
                        )
                    },
                    |span| self.source_blocks[span.terminal_success as usize],
                ),
                failure.map_or(
                    if operation.is_some() {
                        self.exits[4]
                    } else {
                        self.exits[3]
                    },
                    |target| self.source_blocks[target as usize],
                ),
                self.exits[1],
                self.exits[2],
                if matches!(
                    operation,
                    Some(TermControlOperation::MapLookup | TermControlOperation::MapUpdate)
                ) {
                    self.source_blocks[ordinal]
                } else {
                    self.exits[3]
                },
            ];
            let targets = [
                targets[0],
                targets[1],
                targets[2],
                targets[3],
                targets[4],
                self.exits[5],
                self.exits[6],
                self.exits[4],
                self.exits[7],
            ];
            let targets =
                operation_branch_targets(&self.plan, ordinal as u32, targets, &self.source_blocks)?;
            if receipt.branches.len() != targets.len() {
                return Err(TermControlRejection::Semantic);
            }
            let outcome = function.dfg.inst_results(receipt.call)[0];
            for (index, branch) in receipt.branches.iter().enumerate() {
                let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[*branch] else {
                    return Err(TermControlRejection::Semantic);
                };
                let ValueDef::Result(compare, _) = function.dfg.value_def(*arg) else {
                    return Err(TermControlRejection::Semantic);
                };
                let InstructionData::IntCompare {
                    cond: IntCC::Equal, ..
                } = function.dfg.insts[compare]
                else {
                    return Err(TermControlRejection::Semantic);
                };
                let operands = function.dfg.inst_args(compare);
                let next = if index + 1 == targets.len() {
                    self.exits[3]
                } else {
                    function
                        .layout
                        .inst_block(receipt.branches[index + 1])
                        .ok_or(TermControlRejection::Semantic)?
                };
                if operands.len() != 2
                    || operands[0] != outcome
                    || constant(operands[1]) != Some(i64::from(targets[index].0))
                    || blocks[0].block(&function.dfg.value_lists) != targets[index].1
                    || blocks[1].block(&function.dfg.value_lists) != next
                {
                    return Err(TermControlRejection::Semantic);
                }
            }
        }
        for (site, block) in self.plan.sites().iter().zip(&self.source_blocks) {
            if let TermControlFlow::Direct(target) = site.flow {
                let last = function
                    .layout
                    .block_insts(*block)
                    .next_back()
                    .ok_or(TermControlRejection::Semantic)?;
                let InstructionData::Jump { destination, .. } = &function.dfg.insts[last] else {
                    return Err(TermControlRejection::Semantic);
                };
                if destination.block(&function.dfg.value_lists)
                    != self.source_blocks[target as usize]
                {
                    return Err(TermControlRejection::Semantic);
                }
            }
        }
        for (block, exit) in self.exits.iter().zip([
            BODY_RETURN,
            BODY_PENDING,
            BODY_TERMINAL,
            BODY_PROTOCOL_FAILURE,
            BODY_DEOPT,
            BODY_BUDGET,
            BODY_EPOCH,
            BODY_AFTER_EFFECT_HANDOFF,
        ]) {
            let last = function
                .layout
                .block_insts(*block)
                .next_back()
                .ok_or(TermControlRejection::Semantic)?;
            if function.dfg.insts[last].opcode() != Opcode::Return {
                return Err(TermControlRejection::Semantic);
            }
            let args = function.dfg.inst_args(last);
            if args.len() != 1 || constant(args[0]) != Some(exit) {
                return Err(TermControlRejection::Semantic);
            }
        }
        Ok(())
    }
}

// Private draft protocol, not persistent product or integer exit vocabulary.
const BODY_RETURN: i64 = 0;
const BODY_PENDING: i64 = 1;
const BODY_TERMINAL: i64 = 2;
const BODY_PROTOCOL_FAILURE: i64 = 3;
const BODY_DEOPT: i64 = 4;
const BODY_BUDGET: i64 = 5;
const BODY_EPOCH: i64 = 6;
const BODY_AFTER_EFFECT_HANDOFF: i64 = 8;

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
    let budget = builder.create_block();
    let epoch = builder.create_block();
    let after_effect_handoff = builder.create_block();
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
    let mut entry_branches = Vec::new();
    entry_branches
        .try_reserve_exact(blocks.len())
        .map_err(|_| TermControlRejection::Storage)?;
    for (ordinal, block) in blocks.iter().enumerate() {
        let next = if ordinal + 1 == blocks.len() {
            invalid
        } else {
            builder.create_block()
        };
        let equal = builder
            .ins()
            .icmp_imm(IntCC::Equal, selector, ordinal as i64);
        entry_branches.push(builder.ins().brif(equal, *block, &[], next, &[]));
        if ordinal + 1 != blocks.len() {
            builder.switch_to_block(next);
        }
    }
    for (ordinal, site) in plan.sites().iter().enumerate() {
        builder.switch_to_block(blocks[ordinal]);
        match site.flow {
            TermControlFlow::Direct(target) => {
                builder.ins().jump(blocks[target as usize], &[]);
            }
            flow @ (TermControlFlow::Operation { .. }
            | TermControlFlow::BeforeInstructionEscape) => {
                let (operation, success, failure) = match flow {
                    TermControlFlow::Operation {
                        operation,
                        success,
                        failure,
                    } => (Some(operation), success, failure),
                    TermControlFlow::BeforeInstructionEscape => (None, None, None),
                    TermControlFlow::Direct(_) => unreachable!(),
                };
                let site_value = builder.ins().iconst(I32, ordinal as i64);
                let instruction = module
                    .instructions
                    .get(site.source.offset.index())
                    .ok_or(TermControlRejection::Semantic)?;
                let debit = if operation.is_none() {
                    0
                } else {
                    StandardCost::cost(instruction)
                };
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
                let outcome = builder.inst_results(call)[0];
                let targets = [
                    plan.read_span(ordinal as u32).map_or_else(
                        || match success {
                            Some(target) => blocks[target as usize],
                            None if operation == Some(TermControlOperation::Return) => returned,
                            None => invalid,
                        },
                        |span| blocks[span.terminal_success as usize],
                    ),
                    failure.map_or(
                        if operation.is_some() { deopt } else { invalid },
                        |target| blocks[target as usize],
                    ),
                    pending,
                    terminal,
                    if matches!(
                        operation,
                        Some(TermControlOperation::MapLookup | TermControlOperation::MapUpdate)
                    ) {
                        blocks[ordinal]
                    } else {
                        invalid
                    },
                ];
                let targets = [
                    targets[0],
                    targets[1],
                    targets[2],
                    targets[3],
                    targets[4],
                    budget,
                    epoch,
                    deopt,
                    after_effect_handoff,
                ];
                let targets = operation_branch_targets(&plan, ordinal as u32, targets, &blocks)?;
                let mut branches = Vec::new();
                branches
                    .try_reserve_exact(targets.len())
                    .map_err(|_| TermControlRejection::Storage)?;
                for (index, &(tag, target)) in targets.iter().enumerate() {
                    let next = if index + 1 == targets.len() {
                        invalid
                    } else {
                        builder.create_block()
                    };
                    let equal = builder
                        .ins()
                        .icmp_imm(IntCC::Equal, outcome, i64::from(tag));
                    branches.push(builder.ins().brif(equal, target, &[], next, &[]));
                    if index + 1 != targets.len() {
                        builder.switch_to_block(next);
                    }
                }
                calls.push(TermControlCall {
                    ordinal: ordinal as u32,
                    call,
                    debit,
                    poll,
                    branches,
                });
            }
        }
    }
    for (block, exit) in [
        (returned, BODY_RETURN),
        (pending, BODY_PENDING),
        (terminal, BODY_TERMINAL),
        (invalid, BODY_PROTOCOL_FAILURE),
        (deopt, BODY_DEOPT),
        (budget, BODY_BUDGET),
        (epoch, BODY_EPOCH),
        (after_effect_handoff, BODY_AFTER_EFFECT_HANDOFF),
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
        source_blocks: blocks,
        exits: [
            returned,
            pending,
            terminal,
            invalid,
            deopt,
            budget,
            epoch,
            after_effect_handoff,
        ],
        direct_thunk: None,
        entry_branches,
    };
    draft.verify_operation_receipts(module)?;
    Ok(draft)
}

/// Emit the closed entry, body and operation thunk in one original object.
/// No artifact admission, installation or invocation is performed here.
#[allow(
    clippy::result_large_err,
    reason = "retain original typed module and source refusal"
)]
pub(crate) fn emit_term_control_definitions(
    object: &mut cranelift_object::ObjectModule,
    module: &DreamModule,
    function: &FunctionIr,
    entry_name: &str,
    version: dreamvm_native_code::AbiVersion,
) -> Result<TermControlPlan, super::term_entry_adapter::TermEntryAdapterError> {
    emit_prepared_term_control_definitions(
        object,
        lower_term_control(module, function)?,
        entry_name,
        &format!("{entry_name}_body"),
        &format!("{entry_name}_operation"),
        version,
    )
}

/// Consume the original lowered context and packet without rerunning preparation.
#[allow(
    clippy::result_large_err,
    reason = "retain original typed source refusal"
)]
pub(crate) fn emit_prepared_term_control_definitions(
    object: &mut cranelift_object::ObjectModule,
    mut draft: TermControlDraft,
    entry_name: &str,
    body_name: &str,
    thunk_name: &str,
    version: dreamvm_native_code::AbiVersion,
) -> Result<TermControlPlan, super::term_entry_adapter::TermEntryAdapterError> {
    use cranelift_codegen::ir::{InstructionData, Opcode};
    use cranelift_module::{Linkage, Module};
    draft.verify_sealed_operation_receipts()?;
    let mut thunk_context = object.make_context();
    thunk_context.func.signature.call_conv = CallConv::SystemV;
    thunk_context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    thunk_context
        .func
        .signature
        .params
        .extend([AbiParam::new(I32); 3]);
    thunk_context
        .func
        .signature
        .returns
        .push(AbiParam::new(I32));
    let thunk =
        object.declare_function(thunk_name, Linkage::Local, &thunk_context.func.signature)?;
    let thunk_ref = object.declare_func_in_func(thunk, &mut draft.context.func);
    for receipt in &draft.calls {
        let InstructionData::CallIndirect { args, .. } = draft.context.func.dfg.insts[receipt.call]
        else {
            return Err(TermControlRejection::Semantic.into());
        };
        draft.context.func.dfg.insts[receipt.call] = InstructionData::Call {
            opcode: Opcode::Call,
            func_ref: thunk_ref,
            args,
        };
    }
    draft.direct_thunk = Some(thunk_ref);
    draft.verify_sealed_operation_receipts()?;
    let body = object.declare_function(body_name, Linkage::Local, &draft.context.func.signature)?;
    let mut adapter =
        super::term_entry_adapter::emit_term_entry_adapter(object, body, entry_name, version)?;
    let mut helper_signature = Signature::new(CallConv::SystemV);
    helper_signature.params.extend([AbiParam::new(I64); 3]);
    helper_signature.params.extend([AbiParam::new(I32); 3]);
    helper_signature.returns.push(AbiParam::new(I32));
    let helper_signature = thunk_context.func.import_signature(helper_signature);
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut thunk_context.func, &mut frontend);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params: [cranelift_codegen::ir::Value; 7] = builder
        .block_params(entry)
        .try_into()
        .map_err(|_| TermControlRejection::Semantic)?;
    let call = builder
        .ins()
        .call_indirect(helper_signature, params[0], &params[1..]);
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    // The only dynamic edge is the runtime-installed operation under original
    // context handles. No other imports or helper outcomes are introduced.
    if thunk_context.func.dfg.inst_args(call) != params {
        return Err(TermControlRejection::Semantic.into());
    }
    // Verification consumes original CLIF before machine legalization mutates it.
    object.define_function(thunk, &mut thunk_context)?;
    object.define_function(body, &mut draft.context)?;
    object.define_function(adapter.function, &mut adapter.context)?;
    Ok(draft.plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;

    #[test]
    fn maintained_call_ext_loop_seals_its_source_atomic_self_tail_edge() {
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("callext_bif_loop"))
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
                        .is_some_and(|name| name.as_str() == "run")
            })
            .expect("maintained loop function");
        let draft =
            lower_term_control(&module, function).expect("actual one-slot CallExt loop admission");
        draft
            .verify_operation_receipts(&module)
            .expect("source operations, debit, poll and branches agree");
        cranelift_codegen::verify_function(
            &draft.context.func,
            &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
        )
        .expect("actual generated loop CFG verifies");

        let entry = draft.plan.entry();
        let tail_sites: Vec<_> = draft
            .plan
            .sites()
            .iter()
            .enumerate()
            .filter_map(|(ordinal, site)| match site.flow {
                TermControlFlow::Operation {
                    operation: TermControlOperation::CallOnly,
                    success: Some(target),
                    failure: None,
                } => Some((ordinal, site, target)),
                _ => None,
            })
            .collect();
        assert_eq!(tail_sites.len(), 1, "one admitted self-tail operation");
        let (ordinal, site, target) = tail_sites[0];
        assert_eq!(target, entry, "tail call returns to this loan's entry");
        assert!(
            (target as usize) < ordinal,
            "the edge is a backward loop edge"
        );
        assert_eq!(site.opcode_debit, 1, "CallOnly owns its source debit");
        assert!(site.poll_before_operation);
        let call_ip = site.source.offset.index();
        let deallocate_ip = call_ip.checked_sub(1).expect("paired deallocate");
        assert!(module.is_source_atomic_tail_call_deallocation(deallocate_ip));
        assert!(matches!(
            module.instructions.get(deallocate_ip),
            Some(dreamvm_ir::Instruction::Deallocate { n: 1 })
        ));

        for (ordinal, site) in draft.plan.sites().iter().enumerate() {
            for target in match site.flow {
                TermControlFlow::Direct(target) => [Some(target), None],
                TermControlFlow::Operation {
                    success, failure, ..
                } => [success, failure],
                TermControlFlow::BeforeInstructionEscape => [None, None],
            }
            .into_iter()
            .flatten()
            {
                if target as usize <= ordinal {
                    assert_eq!(target, entry, "only the sealed self-tail edge is backward");
                    assert!(matches!(
                        site.flow,
                        TermControlFlow::Operation {
                            operation: TermControlOperation::CallOnly,
                            ..
                        }
                    ));
                }
            }
        }
    }

    #[test]
    fn retained_counter_clause_selection_uses_only_original_successors() {
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .expect("unchanged retained counter");
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module = lower(&representation, &bifs).unwrap();
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "handle_call")
            })
            .unwrap();
        let entry = *module.label_offsets.get(&function.entry).unwrap();
        assert!(matches!(
            module
                .instructions
                .iter()
                .skip(entry)
                .find(|instruction| !matches!(
                    instruction,
                    dreamvm_ir::Instruction::Label { .. }
                        | dreamvm_ir::Instruction::Line { .. }
                        | dreamvm_ir::Instruction::DebugLine { .. }
                )),
            Some(dreamvm_ir::Instruction::SelectVal { .. })
        ));
        let draft =
            lower_term_control(&module, function).expect("original counter clause selection");
        draft
            .verify_operation_receipts(&module)
            .expect("source-bound multi-clause machine branches");
        let selection = draft
            .plan()
            .sites()
            .iter()
            .position(|site| {
                matches!(
                    site.flow,
                    TermControlFlow::Operation {
                        operation: TermControlOperation::SelectVal,
                        ..
                    }
                )
            })
            .unwrap() as u32;
        let targets: Vec<_> = draft.plan().selection_successors(selection).collect();
        assert_eq!(
            targets.len(),
            3,
            "two actual cases and the original default"
        );
        for target in targets {
            assert_eq!(
                draft.plan().selection_outcome(selection, target),
                Some(9 + target)
            );
        }
        assert_eq!(draft.plan().selection_outcome(selection, u32::MAX), None);
        assert_eq!(draft.plan().selection_outcome(u32::MAX, 0), None);
    }

    #[test]
    fn actual_gen_server_transaction_retains_its_complete_source_plan() {
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "native_gen_server_transaction",
        ))
        .expect("committed pinned gen_server fixture");
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module = lower(&representation, &bifs).expect("real transaction lowering");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "handle_call")
            })
            .expect("actual gen_server callback");
        let draft = lower_term_control(&module, function)
            .expect("complete callback CFG, including original send and receive edges");
        draft
            .verify_operation_receipts(&module)
            .expect("original source, debit and poll obligations");
        for site in draft.plan.sites() {
            let instruction = &module.instructions[site.source.offset.index()];
            let expected = if matches!(site.flow, TermControlFlow::BeforeInstructionEscape) {
                0
            } else {
                StandardCost::cost(instruction)
            };
            assert_eq!(
                site.opcode_debit, expected,
                "original callback source debit at {:?}",
                site.source
            );
        }
        for required in [
            TermControlOperation::Send,
            TermControlOperation::LoopRec,
            TermControlOperation::LoopRecEnd,
            TermControlOperation::RemoveMessage,
            TermControlOperation::Wait,
            TermControlOperation::CallExt,
            TermControlOperation::Badmatch,
        ] {
            assert!(
                draft.plan.sites().iter().any(|site| matches!(site.flow,
                    TermControlFlow::Operation { operation, .. } if operation == required
                )),
                "the complete callback retains {required:?}"
            );
        }
    }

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
        let span = draft
            .plan
            .read_spans()
            .first()
            .expect("actual ordered tuple read span");
        assert_eq!(span.heap, span.start + 1);
        assert_eq!(span.projection, span.heap + 1);
        assert_eq!(draft.plan.read_span(span.start), Some(span));
        assert!(span.terminal_success > span.projection);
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
        use cranelift_module::default_libcall_names;
        use cranelift_object::{ObjectBuilder, ObjectModule};
        let isa = cranelift_native::builder()
            .expect("native fixture target")
            .finish(cranelift_codegen::settings::Flags::new(
                cranelift_codegen::settings::builder(),
            ))
            .expect("native fixture ISA");
        let mut object = ObjectModule::new(
            ObjectBuilder::new(isa, "term-fixture", default_libcall_names())
                .expect("actual object producer"),
        );
        let packet = emit_term_control_definitions(
            &mut object,
            &module,
            function,
            "term_fixture",
            dreamvm_native_code::AbiVersion::new(3, 0),
        )
        .expect("actual closed entry/body/thunk graph");
        assert_eq!(packet.fingerprint(), draft.plan.fingerprint());
        let runtime = dreamvm_native_code::RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: std::collections::BTreeMap::new(),
            features: std::collections::BTreeSet::new(),
            capabilities: std::collections::BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: crate::static_catalog::static_bif_abi_fingerprint(&bifs)
                .expect("actual BIF ABI"),
        };
        let prepared = crate::compiler::term_text_provider::PreparedTermTextArtifactBuild::prepare(
            &module, function, &bifs, runtime,
        )
        .expect("exact prepared term artifact");
        let key = prepared.key().clone();
        let emitted = prepared
            .emit(1024 * 1024)
            .expect("closed inspected term artifact");
        assert_eq!(emitted.packet.fingerprint(), draft.plan.fingerprint());
        assert_eq!(
            key.scoped_term_control_fingerprints()
                .expect("separate term key")
                .0,
            dreamvm_native_code::Fingerprint::new(*emitted.packet.fingerprint())
        );
        assert_eq!(emitted.artifact.manifest().definitions().len(), 3);
        emitted
            .artifact
            .manifest()
            .validate_object(emitted.artifact.object())
            .expect("exact manifest object");
        let geometry = super::super::term_entry_adapter::term_prefix_geometry();
        assert_eq!((geometry.runtime.size(), geometry.runtime.align()), (40, 8));
        assert_eq!((geometry.code.size(), geometry.code.align()), (32, 8));
        assert_eq!((geometry.frame.size(), geometry.frame.align()), (40, 8));
        assert_eq!(
            (
                geometry.operation,
                geometry.interrupt,
                geometry.packet,
                geometry.lender,
                geometry.source_ordinal
            ),
            (24, 32, 24, 24, 32)
        );
        let bytes = object.finish().emit().expect("actual machine object");
        assert!(!bytes.is_empty());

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

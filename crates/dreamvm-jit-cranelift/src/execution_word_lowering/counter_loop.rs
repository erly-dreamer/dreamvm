//! Source-complete scalar control for the bounded counters:add loop product.
//!
//! General terms and register banks stay in the original interpreter lender.
//! Generated code owns only the positive Small counter and invocation-local
//! scheduling scalars. The original CallExt is the sole per-iteration helper.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, FuncRef, Inst, InstBuilder, InstructionData, MemFlagsData, Opcode,
    Signature, Value, ValueDef,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::{CostModel, StandardCost};
use dreamvm_ir::{
    DreamModule, FrameState, FunctionIr, Instruction, InstructionReachability, InstructionSource,
    Operand, Register,
};
use dreamvm_native_statepoint::{
    CounterLoopPlan, CounterLoopRejection, CounterLoopRole, CounterLoopSite,
    prepare_counter_loop_plan,
};
use dreamvm_term::{BifRef, BifSymbolizer, fixnum::FIXNUM_MAX};

use super::counter_loop_entry_adapter::{
    COUNTER_BOUNDARY_CANONICAL_BASE, COUNTER_BOUNDARY_ENTRY_ALLOCATE,
    COUNTER_BOUNDARY_STOP_BEFORE_SOURCE, COUNTER_STATUS_CONTINUE, COUNTER_STATUS_PROTOCOL_FAILURE,
    COUNTER_STATUS_REFUSED, CounterLoopPrefixGeometry, counter_loop_prefix_geometry,
};

const SLOT_STEP_CAP: u32 = 500_000;

/// Where one source's effects are actually owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CounterLoopReceiptOwner {
    /// Debit, step, polls, and any scalar role execute in this generated body.
    Generated,
    /// The bounded zero-base escape resumes the original interpreter here.
    CanonicalAfterBaseEscape,
}

/// Actual generated source accounting, joined to one committed plan site.
#[derive(Debug, Clone)]
pub(crate) struct CounterLoopSourceReceipt {
    pub(crate) ordinal: u32,
    pub(crate) source: InstructionSource,
    pub(crate) role: CounterLoopRole,
    pub(crate) owner: CounterLoopReceiptOwner,
    /// CanonicalBase owns this block as its escape edge; canonical suffix sites
    /// intentionally have no generated block.
    pub(crate) block: Option<Block>,
    /// Exact source opcode debit, including zero for free source instructions.
    pub(crate) debit: u32,
    /// Saturating subtract result, absent only for a zero-cost source.
    pub(crate) debit_update: Option<Value>,
    /// Reduction value used by the exact pre-source poll.
    poll_reductions: Option<Value>,
    /// Saturating invocation step update.
    pub(crate) step_update: Option<Value>,
    /// Young pressure shadow used by the exact pre-source poll.
    poll_pressure: Option<Value>,
    /// Budget, step-cap, and pressure branch before source execution.
    pub(crate) budget_pressure_branch: Option<Inst>,
    /// Per-source atomic code-epoch read and comparison.
    pub(crate) code_epoch_load: Option<Inst>,
    pub(crate) code_epoch_compare: Option<Inst>,
    /// Role-specific generated operation, when the role has scalar work.
    pub(crate) operation: Option<Inst>,
    /// The unique canonical external call site.
    pub(crate) call_ext: Option<Inst>,
    /// The one initial canonical Allocate callback.
    pub(crate) initial_allocate: Option<Inst>,
    /// Scalar reloads joined from a successful callback receipt.
    pub(crate) callback_scalar_reloads: Option<[Inst; 4]>,
    /// The zero-base canonical escape callback.
    pub(crate) canonical_base: Option<Inst>,
    /// Trace-generation load and compare immediately guarding an escape edge.
    pub(crate) trace_generation_load: Option<Inst>,
    pub(crate) trace_generation_compare: Option<Inst>,
    /// Same-function tail edge emitted for CallOnly.
    pub(crate) call_only_backedge: Option<Inst>,
}

/// One actual bounded boundary-helper call.
#[derive(Debug, Clone)]
pub(crate) struct CounterLoopBoundaryReceipt {
    pub(crate) mode: u32,
    pub(crate) block: Block,
    pub(crate) call: Inst,
}

/// The original committed source packet and its still-uncompiled CLIF body.
pub(crate) struct CounterLoopDraft {
    pub(crate) plan: CounterLoopPlan,
    pub(crate) context: Context,
    pub(crate) sources: Vec<CounterLoopSourceReceipt>,
    pub(crate) boundaries: Vec<CounterLoopBoundaryReceipt>,
    pub(crate) stop_call: Inst,
    pub(crate) call_ext_signature: cranelift_codegen::ir::SigRef,
    pub(crate) boundary_signature: cranelift_codegen::ir::SigRef,
    pub(crate) call_ext_address: Value,
    pub(crate) boundary_address: Value,
    pub(crate) entry_guard_branch: Inst,
    entry_guard_counter_value: Value,
    pub(crate) call_only_backedge: Inst,
    pub(crate) base_escape: Block,
    pub(crate) trace_edges: Vec<(CounterLoopRole, Inst, Inst, Inst)>,
    pub(crate) runtime_value: Value,
    pub(crate) code_value: Value,
    pub(crate) frame_value: Value,
    epoch_pointer_value: Value,
    observed_epoch_value: Value,
    trace_pointer_value: Value,
    captured_trace_value: Value,
    direct_call_ext_thunk: Option<FuncRef>,
}

impl CounterLoopDraft {
    pub(crate) fn plan(&self) -> &CounterLoopPlan {
        &self.plan
    }

    /// Verify actual CLIF source accounting before machine code rewrites it.
    pub(crate) fn verify_source_receipts(
        &self,
        module: &DreamModule,
    ) -> Result<(), CounterLoopLoweringError> {
        let function = &self.context.func;
        if function.signature.call_conv != CallConv::SystemV
            || function.signature.params != [AbiParam::new(I64); 3]
            || function.signature.returns != [AbiParam::new(I32)]
        {
            return Err(receipt_mismatch("source inventory", None, None));
        }
        if self.sources.len() != self.plan.sites().len()
            || self.plan.sites().len() != self.plan.execution().instructions().len()
            || self.plan.sites().len() > 64
        {
            return Err(receipt_mismatch("source inventory", None, None));
        }
        let binding = self
            .plan
            .execution()
            .bind(module)
            .map_err(|_| receipt_mismatch("source inventory", None, None))?;
        let mut call_exts = Vec::new();
        let mut initial_allocates = Vec::new();
        let mut canonical_bases = Vec::new();
        for (ordinal, (site, receipt)) in self.plan.sites().iter().zip(&self.sources).enumerate() {
            let mismatch = |stage| receipt_mismatch(stage, Some(ordinal as u32), Some(site.role));
            let instruction = binding
                .resolve_instruction(site.source)
                .ok_or(mismatch("source binding"))?;
            let node = self
                .plan
                .execution()
                .instructions()
                .get(ordinal)
                .ok_or(mismatch("source binding"))?;
            if node.source != site.source
                || !matches!(node.reachability, InstructionReachability::Reachable(_))
                || receipt.ordinal != ordinal as u32
                || receipt.source != site.source
                || receipt.role != site.role
                || receipt.debit != site.opcode_debit
                || site.opcode_debit != StandardCost::cost(instruction)
            {
                return Err(mismatch("source binding"));
            }
            let in_base_suffix = is_base_suffix_site(&self.plan, site);
            if in_base_suffix {
                if receipt.owner != CounterLoopReceiptOwner::CanonicalAfterBaseEscape
                    || receipt.debit_update.is_some()
                    || receipt.poll_reductions.is_some()
                    || receipt.step_update.is_some()
                    || receipt.poll_pressure.is_some()
                    || receipt.budget_pressure_branch.is_some()
                    || receipt.code_epoch_load.is_some()
                    || receipt.code_epoch_compare.is_some()
                    || receipt.trace_generation_load.is_some()
                    || receipt.trace_generation_compare.is_some()
                    || receipt.callback_scalar_reloads.is_some()
                {
                    return Err(mismatch("base ownership"));
                }
                if site.role == CounterLoopRole::BaseCaseResult {
                    if receipt.block != Some(self.base_escape) {
                        return Err(mismatch("base ownership"));
                    }
                    let call = receipt.canonical_base.ok_or(mismatch("base ownership"))?;
                    if call
                        != self
                            .boundaries
                            .iter()
                            .find(|boundary| boundary.mode == COUNTER_BOUNDARY_CANONICAL_BASE)
                            .ok_or(mismatch("base ownership"))?
                            .call
                    {
                        return Err(mismatch("base ownership"));
                    }
                    canonical_bases.push(call);
                } else if receipt.block.is_some()
                    || receipt.operation.is_some()
                    || receipt.call_ext.is_some()
                    || receipt.initial_allocate.is_some()
                    || receipt.callback_scalar_reloads.is_some()
                    || receipt.canonical_base.is_some()
                {
                    return Err(mismatch("base ownership"));
                }
                continue;
            }

            if receipt.owner != CounterLoopReceiptOwner::Generated
                || !site.poll_before_operation
                || receipt.block.is_none()
                || receipt.step_update.is_none()
                || receipt.budget_pressure_branch.is_none()
                || receipt.code_epoch_load.is_none()
                || receipt.code_epoch_compare.is_none()
            {
                return Err(mismatch("source poll receipt"));
            }
            let source_block = receipt.block.expect("checked source block");
            let step_value = receipt.step_update.expect("checked step update");
            let poll_reductions = receipt
                .poll_reductions
                .ok_or(mismatch("step and budget poll"))?;
            let poll_pressure = receipt
                .poll_pressure
                .ok_or(mismatch("step and budget poll"))?;
            let poll_branch = receipt
                .budget_pressure_branch
                .expect("checked budget branch");
            let epoch_load = receipt.code_epoch_load.expect("checked epoch load");
            let epoch_compare = receipt.code_epoch_compare.expect("checked epoch compare");
            let step_inst =
                value_result_inst(function, step_value).ok_or(mismatch("step and budget poll"))?;
            if function.layout.inst_block(poll_branch) != Some(source_block)
                || function.dfg.insts[poll_branch].opcode() != Opcode::Brif
                || function.layout.inst_block(step_inst) != Some(source_block)
                || function.layout.inst_block(epoch_load).is_none()
                || function.dfg.insts[epoch_load].opcode() != Opcode::AtomicLoad
                || function.dfg.insts[epoch_compare].opcode() != Opcode::Icmp
                || !self.has_saturating_increment(step_value)
                || !self.has_budget_pressure_poll(
                    poll_branch,
                    poll_reductions,
                    step_value,
                    poll_pressure,
                )
            {
                return Err(mismatch("step and budget poll"));
            }
            let epoch_load_args = function.dfg.inst_args(epoch_load);
            let epoch_compare_args = function.dfg.inst_args(epoch_compare);
            let epoch_value = function.dfg.inst_results(epoch_load).first().copied();
            let InstructionData::IntCompare {
                cond: IntCC::NotEqual,
                ..
            } = function.dfg.insts[epoch_compare]
            else {
                return Err(mismatch("code epoch poll"));
            };
            let InstructionData::Brif { blocks, .. } = function.dfg.insts[poll_branch] else {
                return Err(mismatch("code epoch poll"));
            };
            let stop_block = function
                .layout
                .inst_block(self.stop_call)
                .ok_or(mismatch("code epoch poll"))?;
            let epoch_block = function
                .layout
                .inst_block(epoch_load)
                .ok_or(mismatch("code epoch poll"))?;
            if epoch_load_args != [self.epoch_pointer_value]
                || epoch_compare_args.len() != 2
                || epoch_value != epoch_compare_args.first().copied()
                || epoch_compare_args.get(1).copied() != Some(self.observed_epoch_value)
                || blocks[0].block(&function.dfg.value_lists) != stop_block
                || blocks[1].block(&function.dfg.value_lists) != epoch_block
            {
                return Err(mismatch("code epoch poll"));
            }
            if site.opcode_debit == 0 {
                if receipt.debit_update.is_some() {
                    return Err(mismatch("saturating debit"));
                }
            } else {
                let debit = receipt.debit_update.ok_or(mismatch("saturating debit"))?;
                let select =
                    value_result_inst(function, debit).ok_or(mismatch("saturating debit"))?;
                if function.dfg.insts[select].opcode() != Opcode::Select
                    || !self.has_saturating_subtraction(source_block, debit, site.opcode_debit)
                {
                    return Err(mismatch("saturating debit"));
                }
            }
            if site.role == CounterLoopRole::CallExt {
                let call = receipt.call_ext.ok_or(mismatch("CallExt call"))?;
                if function.layout.inst_block(call).is_none() {
                    return Err(mismatch("CallExt call"));
                }
                let args = function.dfg.inst_args(call);
                if let Some(expected_thunk) = self.direct_call_ext_thunk {
                    let InstructionData::Call { func_ref, .. } = function.dfg.insts[call] else {
                        return Err(mismatch("CallExt call"));
                    };
                    let signature =
                        &function.dfg.signatures[function.dfg.ext_funcs[func_ref].signature];
                    if func_ref != expected_thunk
                        || signature.call_conv != CallConv::SystemV
                        || signature.params
                            != [AbiParam::new(I64); 4]
                                .into_iter()
                                .chain([AbiParam::new(I32)])
                                .collect::<Vec<_>>()
                        || signature.returns != [AbiParam::new(I32)]
                        || args.len() != 5
                        || args[..4]
                            != [
                                self.call_ext_address,
                                self.runtime_value,
                                self.code_value,
                                self.frame_value,
                            ]
                        || constant_i64(function, args[4]) != Some(ordinal as i64)
                    {
                        return Err(mismatch("CallExt call"));
                    }
                } else if function.dfg.insts[call].opcode() != Opcode::CallIndirect
                    || args.len() != 5
                    || constant_i64(function, args[4]) != Some(ordinal as i64)
                {
                    return Err(mismatch("CallExt call"));
                }
                call_exts.push(call);
            } else if receipt.call_ext.is_some() {
                return Err(mismatch("CallExt call"));
            }
            if site.role == CounterLoopRole::Allocate {
                let call = receipt
                    .initial_allocate
                    .ok_or(mismatch("Allocate boundary"))?;
                if function.dfg.insts[call].opcode() != Opcode::CallIndirect {
                    return Err(mismatch("Allocate boundary"));
                }
                initial_allocates.push(call);
            } else if receipt.initial_allocate.is_some() {
                return Err(mismatch("Allocate boundary"));
            }
            if matches!(
                site.role,
                CounterLoopRole::CallExt | CounterLoopRole::Allocate
            ) {
                let reloads = receipt
                    .callback_scalar_reloads
                    .ok_or(mismatch("callback status and reloads"))?;
                let branch = receipt
                    .operation
                    .ok_or(mismatch("callback status and reloads"))?;
                let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
                    return Err(mismatch("callback status and reloads"));
                };
                let call = if site.role == CounterLoopRole::CallExt {
                    receipt.call_ext
                } else {
                    receipt.initial_allocate
                }
                .ok_or(mismatch("callback status and reloads"))?;
                let status = function
                    .dfg
                    .inst_results(call)
                    .first()
                    .copied()
                    .ok_or(mismatch("callback status and reloads"))?;
                if !compare_immediate(
                    function,
                    arg,
                    IntCC::Equal,
                    status,
                    i64::from(COUNTER_STATUS_CONTINUE),
                ) {
                    return Err(mismatch("callback status and reloads"));
                }
                let continue_block = blocks[0].block(&function.dfg.value_lists);
                let geometry = counter_loop_prefix_geometry();
                let fields = [
                    (geometry.small_counter, I64),
                    (geometry.fcalls, I32),
                    (geometry.steps, I32),
                    (geometry.young_pressure, I32),
                ];
                if reloads
                    .iter()
                    .zip(fields)
                    .any(|(load, (expected_offset, ty))| {
                        let InstructionData::Load { arg, offset, .. } = function.dfg.insts[*load]
                        else {
                            return true;
                        };
                        function.layout.inst_block(*load) != Some(continue_block)
                            || arg != self.frame_value
                            || i32::from(offset) != expected_offset as i32
                            || function
                                .dfg
                                .inst_results(*load)
                                .first()
                                .is_none_or(|value| function.dfg.value_type(*value) != ty)
                    })
                {
                    return Err(mismatch("callback status and reloads"));
                }
            } else if receipt.callback_scalar_reloads.is_some() {
                return Err(mismatch("callback status and reloads"));
            }
            match site.role {
                CounterLoopRole::EntryGuard => {
                    let branch = receipt.operation.ok_or(mismatch("EntryGuard branch"))?;
                    let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch]
                    else {
                        return Err(mismatch("EntryGuard branch"));
                    };
                    let target_ip = match source_instruction(module, site.source)? {
                        Instruction::IsEqExact { fail, .. } => *module
                            .label_offsets
                            .get(fail)
                            .ok_or(mismatch("EntryGuard branch"))?,
                        _ => {
                            return Err(mismatch("EntryGuard branch"));
                        }
                    };
                    let target_ordinal = self
                        .plan
                        .sites()
                        .iter()
                        .position(|candidate| candidate.source.offset.index() == target_ip)
                        .ok_or(mismatch("EntryGuard branch"))?;
                    let base_path = self
                        .sources
                        .get(ordinal + 1)
                        .and_then(|source| source.block)
                        .ok_or(mismatch("EntryGuard branch"))?;
                    let loop_path = self
                        .sources
                        .get(target_ordinal)
                        .and_then(|source| source.block)
                        .ok_or(mismatch("EntryGuard branch"))?;
                    if branch != self.entry_guard_branch
                        || !compare_immediate(
                            function,
                            arg,
                            IntCC::Equal,
                            self.entry_guard_counter_value,
                            0,
                        )
                        || blocks[0].block(&function.dfg.value_lists) != base_path
                        || blocks[1].block(&function.dfg.value_lists) != loop_path
                    {
                        return Err(mismatch("EntryGuard branch"));
                    }
                }
                CounterLoopRole::Decrement => {
                    let operation = receipt.operation.ok_or(mismatch("counter decrement"))?;
                    if !matches!(
                        function.dfg.insts[operation],
                        InstructionData::Binary {
                            opcode: Opcode::Iadd,
                            args,
                        } if constant_i64(function, args[1]) == Some(-1)
                    ) || function
                        .dfg
                        .inst_results(operation)
                        .first()
                        .is_none_or(|value| function.dfg.value_type(*value) != I64)
                    {
                        return Err(mismatch("counter decrement"));
                    }
                }
                _ => {}
            }
            if site.role == CounterLoopRole::CallOnly {
                let edge = receipt
                    .call_only_backedge
                    .ok_or(mismatch("CallOnly edge"))?;
                let (_, trace_load, trace_compare, _) = self
                    .trace_edges
                    .first()
                    .copied()
                    .ok_or(mismatch("CallOnly trace fence"))?;
                if edge != self.call_only_backedge
                    || receipt.trace_generation_load != Some(trace_load)
                    || receipt.trace_generation_compare != Some(trace_compare)
                {
                    return Err(mismatch("CallOnly edge"));
                }
            } else if receipt.call_only_backedge.is_some()
                || receipt.trace_generation_load.is_some()
                || receipt.trace_generation_compare.is_some()
            {
                return Err(mismatch("CallOnly edge"));
            }
        }
        if call_exts.len() != 1
            || self.plan.site(CounterLoopRole::CallExt).is_none()
            || initial_allocates.len() != 1
            || canonical_bases.len() != 1
            || self.boundaries.len() != 3
            || self
                .boundaries
                .iter()
                .find(|boundary| boundary.mode == COUNTER_BOUNDARY_ENTRY_ALLOCATE)
                .is_none_or(|boundary| Some(boundary.call) != initial_allocates.first().copied())
            || self
                .boundaries
                .iter()
                .find(|boundary| boundary.mode == COUNTER_BOUNDARY_CANONICAL_BASE)
                .is_none_or(|boundary| Some(boundary.call) != canonical_bases.first().copied())
            || function
                .layout
                .blocks()
                .flat_map(|block| function.layout.block_insts(block))
                .filter(|inst| function.dfg.insts[*inst].opcode() == Opcode::CallIndirect)
                .count()
                != if self.direct_call_ext_thunk.is_some() {
                    3
                } else {
                    4
                }
            || function
                .layout
                .blocks()
                .flat_map(|block| function.layout.block_insts(block))
                .filter(|inst| function.dfg.insts[*inst].opcode() == Opcode::Call)
                .count()
                != usize::from(self.direct_call_ext_thunk.is_some())
            || self
                .boundaries
                .iter()
                .filter(|call| call.mode == COUNTER_BOUNDARY_ENTRY_ALLOCATE)
                .count()
                != 1
            || self
                .boundaries
                .iter()
                .filter(|call| call.mode == COUNTER_BOUNDARY_STOP_BEFORE_SOURCE)
                .count()
                != 1
            || self
                .boundaries
                .iter()
                .filter(|call| call.mode == COUNTER_BOUNDARY_CANONICAL_BASE)
                .count()
                != 1
        {
            return Err(receipt_mismatch(
                "helper count and boundary inventory",
                None,
                None,
            ));
        }
        if self.direct_call_ext_thunk.is_some() {
            let InstructionData::Call { func_ref, .. } = function.dfg.insts[call_exts[0]] else {
                return Err(receipt_mismatch("CallExt thunk call", None, None));
            };
            let signature = &function.dfg.signatures[function.dfg.ext_funcs[func_ref].signature];
            if signature.call_conv != CallConv::SystemV
                || signature.params
                    != [AbiParam::new(I64); 4]
                        .into_iter()
                        .chain([AbiParam::new(I32)])
                        .collect::<Vec<_>>()
                || signature.returns != [AbiParam::new(I32)]
            {
                return Err(receipt_mismatch("CallExt thunk signature", None, None));
            }
        } else {
            self.verify_helper_call(
                call_exts[0],
                self.call_ext_signature,
                4,
                &[I64, I64, I64, I32],
            )
            .map_err(|_| receipt_mismatch("CallExt helper ABI", None, None))?;
        }
        for boundary in &self.boundaries {
            if function.layout.inst_block(boundary.call) != Some(boundary.block)
                || function.dfg.insts[boundary.call].opcode() != Opcode::CallIndirect
                || (boundary.mode == COUNTER_BOUNDARY_CANONICAL_BASE
                    && boundary.block != self.base_escape)
                || (boundary.mode == COUNTER_BOUNDARY_STOP_BEFORE_SOURCE
                    && boundary.call != self.stop_call)
            {
                return Err(receipt_mismatch("boundary helper placement", None, None));
            }
            self.verify_helper_call(
                boundary.call,
                self.boundary_signature,
                5,
                &[I64, I64, I64, I32, I32],
            )
            .map_err(|_| receipt_mismatch("boundary helper ABI", None, None))?;
            let args = function.dfg.inst_args(boundary.call);
            if args.len() != 6 || constant_i64(function, args[5]) != Some(i64::from(boundary.mode))
            {
                return Err(receipt_mismatch("boundary helper mode", None, None));
            }
            if boundary.mode != COUNTER_BOUNDARY_STOP_BEFORE_SOURCE {
                let role = if boundary.mode == COUNTER_BOUNDARY_ENTRY_ALLOCATE {
                    CounterLoopRole::Allocate
                } else {
                    CounterLoopRole::BaseCaseResult
                };
                let expected = role_ordinal(&self.plan, role)
                    .map_err(|_| receipt_mismatch("boundary source ordinal", None, None))?;
                if constant_i64(function, args[4]) != Some(expected as i64) {
                    return Err(receipt_mismatch("boundary source ordinal", None, None));
                }
            } else if function.dfg.value_type(args[4]) != I32 {
                return Err(receipt_mismatch("boundary source ordinal", None, None));
            }
        }
        if function.dfg.insts[self.call_only_backedge].opcode() != Opcode::Jump
            || function
                .layout
                .inst_block(self.call_only_backedge)
                .is_none()
        {
            return Err(receipt_mismatch("loop backedge", None, None));
        }
        let InstructionData::Jump { destination, .. } = function.dfg.insts[self.call_only_backedge]
        else {
            return Err(receipt_mismatch("loop backedge target", None, None));
        };
        if destination.block(&function.dfg.value_lists)
            != self.sources[self.plan.entry() as usize]
                .block
                .ok_or(receipt_mismatch("loop backedge target", None, None))?
            || function.dfg.insts[self.entry_guard_branch].opcode() != Opcode::Brif
        {
            return Err(receipt_mismatch("loop backedge target", None, None));
        }
        if self.trace_edges.len() != 1 {
            return Err(receipt_mismatch("CallOnly trace fence", None, None));
        }
        let (role, trace_load, trace_compare, trace_branch) = self.trace_edges[0];
        let trace_load_args = function.dfg.inst_args(trace_load);
        let trace_compare_args = function.dfg.inst_args(trace_compare);
        let trace_value = function.dfg.inst_results(trace_load).first().copied();
        let InstructionData::IntCompare {
            cond: IntCC::NotEqual,
            ..
        } = function.dfg.insts[trace_compare]
        else {
            return Err(receipt_mismatch("CallOnly trace fence", None, None));
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[trace_branch] else {
            return Err(receipt_mismatch("CallOnly trace fence", None, None));
        };
        let stop_block = function
            .layout
            .inst_block(self.stop_call)
            .ok_or(receipt_mismatch("CallOnly trace fence", None, None))?;
        let backedge_block = function
            .layout
            .inst_block(self.call_only_backedge)
            .ok_or(receipt_mismatch("CallOnly trace fence", None, None))?;
        let branch_compare = value_result_inst(function, arg);
        if role != CounterLoopRole::CallOnly
            || function.layout.inst_block(trace_load).is_none()
            || function.layout.inst_block(trace_compare).is_none()
            || function.dfg.insts[trace_load].opcode() != Opcode::AtomicLoad
            || function.dfg.insts[trace_compare].opcode() != Opcode::Icmp
            || function.dfg.insts[trace_branch].opcode() != Opcode::Brif
            || trace_load_args != [self.trace_pointer_value]
            || trace_compare_args.len() != 2
            || trace_value != trace_compare_args.first().copied()
            || trace_compare_args.get(1).copied() != Some(self.captured_trace_value)
            || branch_compare != Some(trace_compare)
            || blocks[0].block(&function.dfg.value_lists) != stop_block
            || blocks[1].block(&function.dfg.value_lists) != backedge_block
        {
            return Err(receipt_mismatch("CallOnly trace fence", None, None));
        }
        Ok(())
    }

    fn verify_helper_call(
        &self,
        call: Inst,
        signature: cranelift_codegen::ir::SigRef,
        argument_count: usize,
        argument_types: &[cranelift_codegen::ir::Type],
    ) -> Result<(), CounterLoopLoweringError> {
        let function = &self.context.func;
        let InstructionData::CallIndirect { sig_ref, .. } = function.dfg.insts[call] else {
            return Err(CounterLoopLoweringError::Semantic);
        };
        let args = function.dfg.inst_args(call);
        if function.dfg.insts[call].opcode() != Opcode::CallIndirect
            || sig_ref != signature
            || argument_types.len() != argument_count
            || args.len() != argument_count + 1
            || args[0]
                != if argument_count == 4 {
                    self.call_ext_address
                } else {
                    self.boundary_address
                }
            || args[1] != self.runtime_value
            || args[2] != self.code_value
            || args[3] != self.frame_value
            || args[1..]
                .iter()
                .zip(argument_types)
                .any(|(value, ty)| function.dfg.value_type(*value) != *ty)
            || function.dfg.signatures[signature].call_conv != CallConv::SystemV
            || function.dfg.signatures[signature].params
                != argument_types
                    .iter()
                    .copied()
                    .map(AbiParam::new)
                    .collect::<Vec<_>>()
            || function.dfg.signatures[signature].returns != [AbiParam::new(I32)]
        {
            return Err(CounterLoopLoweringError::Semantic);
        }
        Ok(())
    }

    fn verify_prepared_call_ext(
        &self,
        call: Inst,
        ordinal: u32,
    ) -> Result<(), CounterLoopLoweringError> {
        let function = &self.context.func;
        let expected_thunk = self
            .direct_call_ext_thunk
            .ok_or(CounterLoopLoweringError::Semantic)?;
        let InstructionData::Call { func_ref, .. } = function.dfg.insts[call] else {
            return Err(CounterLoopLoweringError::Semantic);
        };
        let signature = &function.dfg.signatures[function.dfg.ext_funcs[func_ref].signature];
        let args = function.dfg.inst_args(call);
        if func_ref != expected_thunk
            || function.dfg.insts[call].opcode() != Opcode::Call
            || function.layout.inst_block(call).is_none()
            || signature.call_conv != CallConv::SystemV
            || signature.params
                != [AbiParam::new(I64); 4]
                    .into_iter()
                    .chain([AbiParam::new(I32)])
                    .collect::<Vec<_>>()
            || signature.returns != [AbiParam::new(I32)]
            || args.len() != 5
            || args[..4]
                != [
                    self.call_ext_address,
                    self.runtime_value,
                    self.code_value,
                    self.frame_value,
                ]
            || constant_i64(function, args[4]) != Some(i64::from(ordinal))
        {
            return Err(CounterLoopLoweringError::Semantic);
        }
        Ok(())
    }

    fn has_saturating_subtraction(&self, block: Block, result: Value, debit: u32) -> bool {
        let function = &self.context.func;
        let Some(select) = value_result_inst(function, result) else {
            return false;
        };
        if function.layout.inst_block(select) != Some(block) {
            return false;
        }
        let args = function.dfg.inst_args(select);
        if args.len() != 3 || constant_i64(function, args[1]) != Some(i64::from(i32::MIN)) {
            return false;
        }
        let subtract_value = args[2];
        let Some(subtract) = value_result_inst(function, subtract_value) else {
            return false;
        };
        let InstructionData::Binary {
            opcode,
            args: add_args,
        } = function.dfg.insts[subtract]
        else {
            return false;
        };
        opcode == Opcode::Iadd
            && add_args.len() == 2
            && constant_i64(function, add_args[1]) == Some(-i64::from(debit))
            && compare_immediate(
                function,
                args[0],
                IntCC::SignedLessThan,
                add_args[0],
                i64::from(i32::MIN) + i64::from(debit),
            )
    }

    fn has_saturating_increment(&self, result: Value) -> bool {
        let function = &self.context.func;
        let Some(select) = value_result_inst(function, result) else {
            return false;
        };
        if function.dfg.insts[select].opcode() != Opcode::Select {
            return false;
        }
        let args = function.dfg.inst_args(select);
        if args.len() != 3 || constant_i32_bits(function, args[1]) != Some(u32::MAX) {
            return false;
        }
        let Some(add) = value_result_inst(function, args[2]) else {
            return false;
        };
        let InstructionData::Binary {
            opcode: Opcode::Iadd,
            args: add_args,
        } = function.dfg.insts[add]
        else {
            return false;
        };
        add_args.len() == 2
            && constant_i64(function, add_args[1]) == Some(1)
            && compare_i32_bits(function, args[0], IntCC::Equal, add_args[0], u32::MAX)
    }

    fn has_budget_pressure_poll(
        &self,
        branch: Inst,
        reductions: Value,
        steps: Value,
        pressure: Value,
    ) -> bool {
        let function = &self.context.func;
        let InstructionData::Brif { arg, .. } = function.dfg.insts[branch] else {
            return false;
        };
        let Some(combined) = value_result_inst(function, arg) else {
            return false;
        };
        if function.dfg.insts[combined].opcode() != Opcode::Bor {
            return false;
        }
        let combined_args = function.dfg.inst_args(combined);
        if combined_args.len() != 2
            || !compare_immediate(
                function,
                combined_args[0],
                IntCC::SignedLessThanOrEqual,
                reductions,
                0,
            )
        {
            return false;
        }
        let Some(step_pressure) = value_result_inst(function, combined_args[1]) else {
            return false;
        };
        if function.dfg.insts[step_pressure].opcode() != Opcode::Bor {
            return false;
        }
        let step_pressure_args = function.dfg.inst_args(step_pressure);
        step_pressure_args.len() == 2
            && compare_immediate(
                function,
                step_pressure_args[0],
                IntCC::UnsignedGreaterThanOrEqual,
                steps,
                i64::from(SLOT_STEP_CAP),
            )
            && compare_immediate(
                function,
                step_pressure_args[1],
                IntCC::NotEqual,
                pressure,
                0,
            )
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CounterLoopLoweringError {
    #[error(transparent)]
    Source(#[from] CounterLoopRejection),
    #[error("counter-loop source, generated CFG, or receipt is inconsistent")]
    Semantic,
    #[error(
        "counter-loop {stage} receipt mismatch at source ordinal {source_ordinal:?} role {role:?}"
    )]
    ReceiptMismatch {
        stage: &'static str,
        source_ordinal: Option<u32>,
        role: Option<CounterLoopRole>,
    },
    #[error("counter-loop compiler draft storage admission failed")]
    Storage,
    #[error("counter-loop backend requires the canonical erlang:-/2 BIF key")]
    SubtractBif,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CounterLoopEmissionError {
    #[error(transparent)]
    Lowering(#[from] CounterLoopLoweringError),
    #[error(transparent)]
    EntryAdapter(#[from] super::counter_loop_entry_adapter::CounterLoopEntryAdapterError),
    #[error(transparent)]
    Module(#[from] cranelift_module::ModuleError),
}

/// Lower one committed counters:add/3 whole-loop plan into scalar CLIF.
///
/// The returned draft owns both the committed source plan and the original
/// CLIF context. Call `verify_source_receipts` before codegen mutates the CLIF.
#[allow(
    clippy::result_large_err,
    reason = "keep the source rejection typed and retain the context inline"
)]
pub(crate) fn lower_counter_loop(
    module: &DreamModule,
    function: &FunctionIr,
    subtract_bif: BifRef,
) -> Result<CounterLoopDraft, CounterLoopLoweringError> {
    if BifTable::new()
        .symbolize_bif(subtract_bif)
        .is_none_or(|mfa| {
            mfa.module.as_str() != "erlang" || mfa.function.as_str() != "-" || mfa.arity != 2
        })
    {
        return Err(CounterLoopLoweringError::SubtractBif);
    }
    let plan = prepare_counter_loop_plan(module, function, subtract_bif)?;
    verify_plan_sources(module, function, subtract_bif, &plan)?;
    let geometry = counter_loop_prefix_geometry();
    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));

    let mut call_ext = Signature::new(CallConv::SystemV);
    call_ext.params.extend([AbiParam::new(I64); 3]);
    call_ext.params.push(AbiParam::new(I32));
    call_ext.returns.push(AbiParam::new(I32));
    let call_ext_signature = context.func.import_signature(call_ext);
    let mut boundary = Signature::new(CallConv::SystemV);
    boundary.params.extend([AbiParam::new(I64); 3]);
    boundary.params.extend([AbiParam::new(I32); 2]);
    boundary.returns.push(AbiParam::new(I32));
    let boundary_signature = context.func.import_signature(boundary);

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let invalid_input = builder.create_block();
    let protocol_failure = builder.create_block();
    let propagate = builder.create_block();
    let stop_before_source = builder.create_block();
    let body_entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.append_block_param(propagate, I32);
    builder.append_block_param(stop_before_source, I32);

    let mut blocks = Vec::new();
    blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| CounterLoopLoweringError::Storage)?;
    for site in plan.sites() {
        let is_base_suffix = is_base_suffix_site(&plan, site);
        if is_base_suffix && site.role != CounterLoopRole::BaseCaseResult {
            blocks.push(None);
        } else {
            blocks.push(Some(builder.create_block()));
        }
    }
    let mut epoch_blocks = Vec::new();
    let mut operation_blocks = Vec::new();
    epoch_blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| CounterLoopLoweringError::Storage)?;
    operation_blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| CounterLoopLoweringError::Storage)?;
    for site in plan.sites() {
        if site.role == CounterLoopRole::BaseCaseResult || is_base_suffix_site(&plan, site) {
            epoch_blocks.push(None);
            operation_blocks.push(None);
        } else {
            epoch_blocks.push(Some(builder.create_block()));
            operation_blocks.push(Some(builder.create_block()));
        }
    }
    let allocate_initial = builder.create_block();
    let allocate_join = builder.create_block();
    let call_ext_continue = builder.create_block();
    let call_only_edge = builder.create_block();
    let base_escape = blocks[role_ordinal(&plan, CounterLoopRole::BaseCaseResult)?]
        .ok_or(CounterLoopLoweringError::Semantic)?;

    builder.switch_to_block(entry);
    let params = builder.block_params(entry);
    let runtime = params[0];
    let code = params[1];
    let frame = params[2];
    let small_counter = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        frame,
        geometry.small_counter as i32,
    );
    let fcalls = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame, geometry.fcalls as i32);
    let steps = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame, geometry.steps as i32);
    let pressure = builder.ins().load(
        I32,
        MemFlagsData::trusted(),
        frame,
        geometry.young_pressure as i32,
    );
    let nonzero = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThan, small_counter, 0);
    let within_fixnum =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, small_counter, FIXNUM_MAX);
    let valid_counter = builder.ins().band(nonzero, within_fixnum);
    builder
        .ins()
        .brif(valid_counter, body_entry, &[], invalid_input, &[]);

    let counter = builder.declare_var(I64);
    let reductions = builder.declare_var(I32);
    let step_count = builder.declare_var(I32);
    let young_pressure = builder.declare_var(I32);
    let logical_frame_open = builder.declare_var(I32);
    let first_allocate = builder.declare_var(I32);
    builder.switch_to_block(body_entry);
    builder.def_var(counter, small_counter);
    builder.def_var(reductions, fcalls);
    builder.def_var(step_count, steps);
    builder.def_var(young_pressure, pressure);
    let closed = builder.ins().iconst(I32, 0);
    let first = builder.ins().iconst(I32, 1);
    builder.def_var(logical_frame_open, closed);
    builder.def_var(first_allocate, first);
    let entry_ordinal =
        usize::try_from(plan.entry()).map_err(|_| CounterLoopLoweringError::Semantic)?;
    let entry_source = blocks
        .get(entry_ordinal)
        .and_then(|block| *block)
        .ok_or(CounterLoopLoweringError::Semantic)?;
    let boundary_address = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        geometry.boundary as i32,
    );
    let call_ext_address = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        geometry.call_ext as i32,
    );
    let epoch_pointer = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        geometry.code_epoch as i32,
    );
    let trace_pointer = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        geometry.selected_trace_generation as i32,
    );
    let observed_epoch = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        code,
        geometry.observed_code_epoch as i32,
    );
    let captured_trace = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        code,
        geometry.captured_trace_generation as i32,
    );
    builder.ins().jump(entry_source, &[]);

    let mut sources = Vec::new();
    sources
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| CounterLoopLoweringError::Storage)?;
    let mut boundaries = Vec::new();
    boundaries
        .try_reserve_exact(3)
        .map_err(|_| CounterLoopLoweringError::Storage)?;
    let mut entry_guard_branch = None;
    let mut entry_guard_counter_value = None;
    let mut call_only_backedge = None;
    let mut trace_edges = Vec::new();
    trace_edges
        .try_reserve_exact(2)
        .map_err(|_| CounterLoopLoweringError::Storage)?;

    for (ordinal, site) in plan.sites().iter().enumerate() {
        let in_base_suffix = is_base_suffix_site(&plan, site);
        if in_base_suffix && site.role != CounterLoopRole::BaseCaseResult {
            sources.push(CounterLoopSourceReceipt {
                ordinal: ordinal as u32,
                source: site.source,
                role: site.role,
                owner: CounterLoopReceiptOwner::CanonicalAfterBaseEscape,
                block: None,
                debit: site.opcode_debit,
                debit_update: None,
                poll_reductions: None,
                step_update: None,
                poll_pressure: None,
                budget_pressure_branch: None,
                code_epoch_load: None,
                code_epoch_compare: None,
                operation: None,
                call_ext: None,
                initial_allocate: None,
                callback_scalar_reloads: None,
                canonical_base: None,
                trace_generation_load: None,
                trace_generation_compare: None,
                call_only_backedge: None,
            });
            continue;
        }

        if site.role == CounterLoopRole::BaseCaseResult {
            let source_block = blocks[ordinal].ok_or(CounterLoopLoweringError::Semantic)?;
            builder.switch_to_block(source_block);
            let ordinal_value = builder.ins().iconst(I32, ordinal as i64);
            builder.ins().store(
                MemFlagsData::trusted(),
                ordinal_value,
                frame,
                geometry.source_ordinal as i32,
            );
            let mode = builder
                .ins()
                .iconst(I32, i64::from(COUNTER_BOUNDARY_CANONICAL_BASE));
            let call = builder.ins().call_indirect(
                boundary_signature,
                boundary_address,
                &[runtime, code, frame, ordinal_value, mode],
            );
            let status = builder.inst_results(call)[0];
            boundaries.push(CounterLoopBoundaryReceipt {
                mode: COUNTER_BOUNDARY_CANONICAL_BASE,
                block: source_block,
                call,
            });
            sources.push(CounterLoopSourceReceipt {
                ordinal: ordinal as u32,
                source: site.source,
                role: site.role,
                owner: CounterLoopReceiptOwner::CanonicalAfterBaseEscape,
                block: Some(source_block),
                debit: site.opcode_debit,
                debit_update: None,
                poll_reductions: None,
                step_update: None,
                poll_pressure: None,
                budget_pressure_branch: None,
                code_epoch_load: None,
                code_epoch_compare: None,
                operation: Some(call),
                call_ext: None,
                initial_allocate: None,
                callback_scalar_reloads: None,
                canonical_base: Some(call),
                trace_generation_load: None,
                trace_generation_compare: None,
                call_only_backedge: None,
            });
            builder.ins().return_(&[status]);
            continue;
        }

        let source_block = blocks[ordinal].ok_or(CounterLoopLoweringError::Semantic)?;
        builder.switch_to_block(source_block);
        let source_ordinal = builder.ins().iconst(I32, ordinal as i64);
        let current_fcalls = builder.use_var(reductions);
        let current_steps = builder.use_var(step_count);
        builder.ins().store(
            MemFlagsData::trusted(),
            source_ordinal,
            frame,
            geometry.source_ordinal as i32,
        );
        let debit_update = if site.opcode_debit == 0 {
            None
        } else {
            let debit = i64::from(site.opcode_debit);
            let below_floor = builder.ins().icmp_imm(
                IntCC::SignedLessThan,
                current_fcalls,
                i64::from(i32::MIN) + debit,
            );
            let subtracted = builder.ins().iadd_imm(current_fcalls, -debit);
            let floor = builder.ins().iconst(I32, i64::from(i32::MIN));
            let updated = builder.ins().select(below_floor, floor, subtracted);
            builder.def_var(reductions, updated);
            Some(updated)
        };
        let after_debit = builder.use_var(reductions);
        let max_steps = builder.ins().iconst(I32, i64::from(u32::MAX));
        let saturated_steps =
            builder
                .ins()
                .icmp_imm(IntCC::Equal, current_steps, i64::from(u32::MAX));
        let incremented_steps = builder.ins().iadd_imm(current_steps, 1);
        let next_steps = builder
            .ins()
            .select(saturated_steps, max_steps, incremented_steps);
        builder.def_var(step_count, next_steps);
        let after_steps = builder.use_var(step_count);
        let current_counter = builder.use_var(counter);
        let current_pressure = builder.use_var(young_pressure);
        for (value, offset) in [
            (current_counter, geometry.small_counter),
            (after_debit, geometry.fcalls),
            (after_steps, geometry.steps),
            (current_pressure, geometry.young_pressure),
        ] {
            builder
                .ins()
                .store(MemFlagsData::trusted(), value, frame, offset as i32);
        }
        let budget_spent = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, after_debit, 0);
        let step_cap = builder.ins().icmp_imm(
            IntCC::UnsignedGreaterThanOrEqual,
            after_steps,
            i64::from(SLOT_STEP_CAP),
        );
        let pressure_present = builder.ins().icmp_imm(IntCC::NotEqual, current_pressure, 0);
        let step_or_pressure = builder.ins().bor(step_cap, pressure_present);
        let stop_poll = builder.ins().bor(budget_spent, step_or_pressure);
        let poll_branch = builder.ins().brif(
            stop_poll,
            stop_before_source,
            &[BlockArg::from(source_ordinal)],
            epoch_blocks[ordinal].ok_or(CounterLoopLoweringError::Semantic)?,
            &[],
        );

        let epoch_block = epoch_blocks[ordinal].ok_or(CounterLoopLoweringError::Semantic)?;
        let operation_block =
            operation_blocks[ordinal].ok_or(CounterLoopLoweringError::Semantic)?;
        builder.switch_to_block(epoch_block);
        // Cranelift's atomic_load is sequentially consistent. This is stronger
        // than the Acquire source contract and prevents cross-site hoisting.
        let live_epoch = builder
            .ins()
            .atomic_load(I64, MemFlagsData::trusted(), epoch_pointer);
        let epoch_changed = builder
            .ins()
            .icmp(IntCC::NotEqual, live_epoch, observed_epoch);
        let _epoch_branch = builder.ins().brif(
            epoch_changed,
            stop_before_source,
            &[BlockArg::from(source_ordinal)],
            operation_block,
            &[],
        );

        builder.switch_to_block(operation_block);
        let mut role_operation = None;
        let mut call_ext = None;
        let mut initial_allocate = None;
        let mut callback_scalar_reloads = None;
        let canonical_base = None;
        let mut trace_load_receipt = None;
        let mut trace_compare_receipt = None;
        let mut tail_backedge = None;

        match site.role {
            CounterLoopRole::Marker => {
                let next = next_block(&blocks, ordinal)?;
                builder.ins().jump(next, &[]);
            }
            CounterLoopRole::EntryGuard => {
                let next = next_block(&blocks, ordinal)?;
                let instruction = source_instruction(module, site.source)?;
                let Instruction::IsEqExact { fail, .. } = instruction else {
                    return Err(CounterLoopLoweringError::Semantic);
                };
                let target_ip = *module
                    .label_offsets
                    .get(fail)
                    .ok_or(CounterLoopLoweringError::Semantic)?;
                let target_ordinal = plan
                    .sites()
                    .iter()
                    .position(|candidate| candidate.source.offset.index() == target_ip)
                    .ok_or(CounterLoopLoweringError::Semantic)?;
                let target = blocks[target_ordinal].ok_or(CounterLoopLoweringError::Semantic)?;
                let guard_counter = builder.use_var(counter);
                let zero = builder.ins().icmp_imm(IntCC::Equal, guard_counter, 0);
                let branch = builder.ins().brif(zero, next, &[], target, &[]);
                entry_guard_branch = Some(branch);
                entry_guard_counter_value = Some(guard_counter);
                role_operation = Some(branch);
            }
            CounterLoopRole::BaseCaseResult => unreachable!("base source handled above"),
            CounterLoopRole::BaseCaseReturn => {
                return Err(CounterLoopLoweringError::Semantic);
            }
            CounterLoopRole::Allocate => {
                let frame_open = builder.use_var(logical_frame_open);
                let closed = builder.ins().icmp_imm(IntCC::Equal, frame_open, 0);
                let first_allocation = builder.use_var(first_allocate);
                let is_first = builder.ins().icmp_imm(IntCC::Equal, first_allocation, 1);
                let first_path = builder.create_block();
                let reopen_path = builder.create_block();
                let check_first = builder.create_block();
                builder
                    .ins()
                    .brif(closed, check_first, &[], protocol_failure, &[]);
                builder.switch_to_block(check_first);
                builder
                    .ins()
                    .brif(is_first, first_path, &[], reopen_path, &[]);
                builder.switch_to_block(first_path);
                let ordinal_value = builder.ins().iconst(I32, ordinal as i64);
                let mode = builder
                    .ins()
                    .iconst(I32, i64::from(COUNTER_BOUNDARY_ENTRY_ALLOCATE));
                let call = builder.ins().call_indirect(
                    boundary_signature,
                    boundary_address,
                    &[runtime, code, frame, ordinal_value, mode],
                );
                let status = builder.inst_results(call)[0];
                let continue_status = builder.ins().icmp_imm(
                    IntCC::Equal,
                    status,
                    i64::from(COUNTER_STATUS_CONTINUE),
                );
                let noncontinue = builder.create_block();
                let status_branch =
                    builder
                        .ins()
                        .brif(continue_status, allocate_initial, &[], noncontinue, &[]);
                builder.switch_to_block(noncontinue);
                builder.ins().jump(propagate, &[BlockArg::from(status)]);
                boundaries.push(CounterLoopBoundaryReceipt {
                    mode: COUNTER_BOUNDARY_ENTRY_ALLOCATE,
                    block: first_path,
                    call,
                });
                builder.switch_to_block(allocate_initial);
                callback_scalar_reloads = Some(reload_scalars(
                    &mut builder,
                    frame,
                    geometry,
                    counter,
                    reductions,
                    step_count,
                    young_pressure,
                )?);
                let opened = builder.ins().iconst(I32, 1);
                let allocated = builder.ins().iconst(I32, 0);
                builder.def_var(logical_frame_open, opened);
                builder.def_var(first_allocate, allocated);
                builder.ins().jump(allocate_join, &[]);
                builder.switch_to_block(reopen_path);
                let opened = builder.ins().iconst(I32, 1);
                builder.def_var(logical_frame_open, opened);
                builder.ins().jump(allocate_join, &[]);
                builder.switch_to_block(allocate_join);
                builder.ins().jump(next_block(&blocks, ordinal)?, &[]);
                initial_allocate = Some(call);
                role_operation = Some(status_branch);
            }
            CounterLoopRole::CallExt => {
                let frame_open = builder.use_var(logical_frame_open);
                let open = builder.ins().icmp_imm(IntCC::Equal, frame_open, 1);
                let call_block = builder.create_block();
                builder
                    .ins()
                    .brif(open, call_block, &[], protocol_failure, &[]);
                builder.switch_to_block(call_block);
                let ordinal_value = builder.ins().iconst(I32, ordinal as i64);
                let call = builder.ins().call_indirect(
                    call_ext_signature,
                    call_ext_address,
                    &[runtime, code, frame, ordinal_value],
                );
                let status = builder.inst_results(call)[0];
                let continue_status = builder.ins().icmp_imm(
                    IntCC::Equal,
                    status,
                    i64::from(COUNTER_STATUS_CONTINUE),
                );
                let noncontinue = builder.create_block();
                let status_branch =
                    builder
                        .ins()
                        .brif(continue_status, call_ext_continue, &[], noncontinue, &[]);
                builder.switch_to_block(noncontinue);
                builder.ins().jump(propagate, &[BlockArg::from(status)]);
                builder.switch_to_block(call_ext_continue);
                callback_scalar_reloads = Some(reload_scalars(
                    &mut builder,
                    frame,
                    geometry,
                    counter,
                    reductions,
                    step_count,
                    young_pressure,
                )?);
                builder.ins().jump(next_block(&blocks, ordinal)?, &[]);
                call_ext = Some(call);
                role_operation = Some(status_branch);
            }
            CounterLoopRole::Decrement => {
                let current_counter = builder.use_var(counter);
                let value = builder.ins().iadd_imm(current_counter, -1);
                let instruction = value_result_inst(builder.func, value)
                    .ok_or(CounterLoopLoweringError::Semantic)?;
                builder.def_var(counter, value);
                builder.ins().jump(next_block(&blocks, ordinal)?, &[]);
                role_operation = Some(instruction);
            }
            CounterLoopRole::Deallocate => {
                let frame_open = builder.use_var(logical_frame_open);
                let open = builder.ins().icmp_imm(IntCC::Equal, frame_open, 1);
                let close = builder.create_block();
                builder.ins().brif(open, close, &[], protocol_failure, &[]);
                builder.switch_to_block(close);
                let closed_value = builder.ins().iconst(I32, 0);
                builder.def_var(logical_frame_open, closed_value);
                role_operation = Some(
                    value_result_inst(builder.func, closed_value)
                        .ok_or(CounterLoopLoweringError::Semantic)?,
                );
                builder.ins().jump(next_block(&blocks, ordinal)?, &[]);
            }
            CounterLoopRole::CallOnly => {
                let frame_open = builder.use_var(logical_frame_open);
                let closed = builder.ins().icmp_imm(IntCC::Equal, frame_open, 0);
                let trace_block = builder.create_block();
                builder
                    .ins()
                    .brif(closed, trace_block, &[], protocol_failure, &[]);
                builder.switch_to_block(trace_block);
                let trace = builder
                    .ins()
                    .atomic_load(I64, MemFlagsData::trusted(), trace_pointer);
                let trace_changed = builder.ins().icmp(IntCC::NotEqual, trace, captured_trace);
                let ordinal_value = builder.ins().iconst(I32, ordinal as i64);
                let trace_branch = builder.ins().brif(
                    trace_changed,
                    stop_before_source,
                    &[BlockArg::from(ordinal_value)],
                    call_only_edge,
                    &[],
                );
                let load_inst = value_result_inst(builder.func, trace)
                    .ok_or(CounterLoopLoweringError::Semantic)?;
                let compare_inst = value_result_inst(builder.func, trace_changed)
                    .ok_or(CounterLoopLoweringError::Semantic)?;
                trace_edges.push((site.role, load_inst, compare_inst, trace_branch));
                trace_load_receipt = Some(load_inst);
                trace_compare_receipt = Some(compare_inst);
                role_operation = Some(trace_branch);
                builder.switch_to_block(call_only_edge);
                let backedge = builder.ins().jump(entry_source, &[]);
                call_only_backedge = Some(backedge);
                tail_backedge = Some(backedge);
            }
            CounterLoopRole::SaveCounter
            | CounterLoopRole::SaveReference
            | CounterLoopRole::SetIndex
            | CounterLoopRole::SetDelta
            | CounterLoopRole::RestoreReference => {
                builder.ins().jump(next_block(&blocks, ordinal)?, &[]);
            }
        }
        sources.push(CounterLoopSourceReceipt {
            ordinal: ordinal as u32,
            source: site.source,
            role: site.role,
            owner: if in_base_suffix {
                CounterLoopReceiptOwner::CanonicalAfterBaseEscape
            } else {
                CounterLoopReceiptOwner::Generated
            },
            block: Some(source_block),
            debit: site.opcode_debit,
            debit_update,
            poll_reductions: Some(after_debit),
            step_update: Some(next_steps),
            poll_pressure: Some(current_pressure),
            budget_pressure_branch: Some(poll_branch),
            code_epoch_load: Some(
                value_result_inst(builder.func, live_epoch)
                    .ok_or(CounterLoopLoweringError::Semantic)?,
            ),
            code_epoch_compare: Some(
                value_result_inst(builder.func, epoch_changed)
                    .ok_or(CounterLoopLoweringError::Semantic)?,
            ),
            operation: role_operation,
            call_ext,
            initial_allocate,
            callback_scalar_reloads,
            canonical_base,
            trace_generation_load: trace_load_receipt,
            trace_generation_compare: trace_compare_receipt,
            call_only_backedge: tail_backedge,
        });
    }

    builder.switch_to_block(stop_before_source);
    let stop_ordinal = builder.block_params(stop_before_source)[0];
    let stop_mode = builder
        .ins()
        .iconst(I32, i64::from(COUNTER_BOUNDARY_STOP_BEFORE_SOURCE));
    let stop_call = builder.ins().call_indirect(
        boundary_signature,
        boundary_address,
        &[runtime, code, frame, stop_ordinal, stop_mode],
    );
    let stop_status = builder.inst_results(stop_call)[0];
    builder.ins().return_(&[stop_status]);
    boundaries.push(CounterLoopBoundaryReceipt {
        mode: COUNTER_BOUNDARY_STOP_BEFORE_SOURCE,
        block: stop_before_source,
        call: stop_call,
    });

    builder.switch_to_block(propagate);
    let propagated_status = builder.block_params(propagate)[0];
    builder.ins().return_(&[propagated_status]);
    builder.switch_to_block(invalid_input);
    let refused_status = builder.ins().iconst(I32, i64::from(COUNTER_STATUS_REFUSED));
    builder.ins().return_(&[refused_status]);
    builder.switch_to_block(protocol_failure);
    let protocol_status = builder
        .ins()
        .iconst(I32, i64::from(COUNTER_STATUS_PROTOCOL_FAILURE));
    builder.ins().return_(&[protocol_status]);
    builder.seal_all_blocks();
    builder.finalize();

    let draft = CounterLoopDraft {
        plan,
        context,
        sources,
        boundaries,
        stop_call,
        call_ext_signature,
        boundary_signature,
        call_ext_address,
        boundary_address,
        entry_guard_branch: entry_guard_branch.ok_or(CounterLoopLoweringError::Semantic)?,
        entry_guard_counter_value: entry_guard_counter_value
            .ok_or(CounterLoopLoweringError::Semantic)?,
        call_only_backedge: call_only_backedge.ok_or(CounterLoopLoweringError::Semantic)?,
        base_escape,
        trace_edges,
        runtime_value: runtime,
        code_value: code,
        frame_value: frame,
        epoch_pointer_value: epoch_pointer,
        observed_epoch_value: observed_epoch,
        trace_pointer_value: trace_pointer,
        captured_trace_value: captured_trace,
        direct_call_ext_thunk: None,
    };
    draft.verify_source_receipts(module)?;
    Ok(draft)
}

/// Define the checked entry, scalar body, and prepared CallExt thunk in one
/// object. The body retains one direct edge to the local thunk; the thunk
/// dispatches through the callback pointer carried by the checked runtime
/// prefix.
#[allow(
    clippy::result_large_err,
    reason = "retain the original source refusal and prepared module errors"
)]
pub(crate) fn emit_prepared_counter_loop_definitions(
    object: &mut cranelift_object::ObjectModule,
    mut draft: CounterLoopDraft,
    entry_name: &str,
    body_name: &str,
    call_ext_thunk_name: &str,
    version: dreamvm_native_code::AbiVersion,
) -> Result<CounterLoopPlan, CounterLoopEmissionError> {
    use cranelift_module::{Linkage, Module};

    if draft.direct_call_ext_thunk.is_some() {
        return Err(CounterLoopLoweringError::Semantic.into());
    }
    let call_ext = draft
        .sources
        .iter()
        .find(|receipt| receipt.role == CounterLoopRole::CallExt)
        .and_then(|receipt| receipt.call_ext)
        .ok_or(CounterLoopLoweringError::Semantic)?;
    draft.verify_helper_call(call_ext, draft.call_ext_signature, 4, &[I64, I64, I64, I32])?;
    let ordinal = draft
        .sources
        .iter()
        .find(|receipt| receipt.role == CounterLoopRole::CallExt)
        .map(|receipt| receipt.ordinal)
        .ok_or(CounterLoopLoweringError::Semantic)?;
    let call_args = draft.context.func.dfg.inst_args(call_ext);
    if call_args.len() != 5
        || constant_i64(&draft.context.func, call_args[4]) != Some(i64::from(ordinal))
    {
        return Err(CounterLoopLoweringError::Semantic.into());
    }

    let mut thunk_context = object.make_context();
    thunk_context.func.signature.call_conv = CallConv::SystemV;
    thunk_context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    thunk_context.func.signature.params.push(AbiParam::new(I32));
    thunk_context
        .func
        .signature
        .returns
        .push(AbiParam::new(I32));
    let thunk = object.declare_function(
        call_ext_thunk_name,
        Linkage::Local,
        &thunk_context.func.signature,
    )?;
    let thunk_ref = object.declare_func_in_func(thunk, &mut draft.context.func);
    let InstructionData::CallIndirect { args, .. } = draft.context.func.dfg.insts[call_ext] else {
        return Err(CounterLoopLoweringError::Semantic.into());
    };
    draft.context.func.dfg.insts[call_ext] = InstructionData::Call {
        opcode: Opcode::Call,
        func_ref: thunk_ref,
        args,
    };
    draft.direct_call_ext_thunk = Some(thunk_ref);
    draft.verify_prepared_call_ext(call_ext, ordinal)?;

    let body = object.declare_function(body_name, Linkage::Local, &draft.context.func.signature)?;
    let mut entry = super::counter_loop_entry_adapter::emit_counter_loop_entry_adapter(
        object, body, entry_name, version,
    )?;

    let mut callback_signature = Signature::new(CallConv::SystemV);
    callback_signature.params.extend([AbiParam::new(I64); 3]);
    callback_signature.params.push(AbiParam::new(I32));
    callback_signature.returns.push(AbiParam::new(I32));
    let callback_signature = thunk_context.func.import_signature(callback_signature);
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut thunk_context.func, &mut frontend);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    let params: [Value; 5] = builder
        .block_params(block)
        .try_into()
        .map_err(|_| CounterLoopLoweringError::Semantic)?;
    let callback = builder
        .ins()
        .call_indirect(callback_signature, params[0], &params[1..]);
    let status = builder.inst_results(callback)[0];
    builder.ins().return_(&[status]);
    builder.seal_all_blocks();
    builder.finalize();
    if thunk_context.func.dfg.inst_args(callback) != params
        || thunk_context.func.signature.call_conv != CallConv::SystemV
        || thunk_context.func.signature.params
            != [AbiParam::new(I64); 4]
                .into_iter()
                .chain([AbiParam::new(I32)])
                .collect::<Vec<_>>()
        || thunk_context.func.signature.returns != [AbiParam::new(I32)]
    {
        return Err(CounterLoopLoweringError::Semantic.into());
    }

    object.define_function(thunk, &mut thunk_context)?;
    object.define_function(body, &mut draft.context)?;
    object.define_function(entry.function, &mut entry.context)?;
    Ok(draft.plan)
}

fn verify_plan_sources(
    module: &DreamModule,
    function: &FunctionIr,
    subtract_bif: BifRef,
    plan: &CounterLoopPlan,
) -> Result<(), CounterLoopLoweringError> {
    if function.arity != 2
        || plan.sites().len() != plan.execution().instructions().len()
        || plan.site(CounterLoopRole::EntryGuard).is_none()
        || plan.site(CounterLoopRole::BaseCaseResult).is_none()
        || plan.site(CounterLoopRole::BaseCaseReturn).is_none()
        || plan.site(CounterLoopRole::Allocate).is_none()
        || plan.site(CounterLoopRole::CallExt).is_none()
        || plan.site(CounterLoopRole::Decrement).is_none()
        || plan.site(CounterLoopRole::Deallocate).is_none()
        || plan.site(CounterLoopRole::CallOnly).is_none()
    {
        return Err(CounterLoopLoweringError::Semantic);
    }
    let binding = plan
        .execution()
        .bind(module)
        .map_err(|_| CounterLoopLoweringError::Semantic)?;
    for (index, site) in plan.sites().iter().enumerate() {
        let node = plan
            .execution()
            .instructions()
            .get(index)
            .ok_or(CounterLoopLoweringError::Semantic)?;
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(CounterLoopLoweringError::Semantic)?;
        if node.source != site.source
            || !matches!(node.reachability, InstructionReachability::Reachable(_))
            || site.opcode_debit != StandardCost::cost(instruction)
            || !site.poll_before_operation
            || !valid_role_instruction(instruction, site.role, subtract_bif)
        {
            return Err(CounterLoopLoweringError::Semantic);
        }
    }
    let guard = plan
        .site(CounterLoopRole::EntryGuard)
        .ok_or(CounterLoopLoweringError::Semantic)?;
    let guard_instruction = source_instruction(module, guard.source)?;
    let Instruction::IsEqExact { a, b, .. } = guard_instruction else {
        return Err(CounterLoopLoweringError::Semantic);
    };
    if !matches!(a, Operand::Register(Register::X(1)))
        || !matches!(b, Operand::Literal(value) if value.as_small() == Some(0))
        || guard.frame != FrameState::NoFrame
    {
        return Err(CounterLoopLoweringError::Semantic);
    }
    Ok(())
}

fn valid_role_instruction(
    instruction: &Instruction,
    role: CounterLoopRole,
    subtract_bif: BifRef,
) -> bool {
    match role {
        CounterLoopRole::Marker => matches!(
            instruction,
            Instruction::Label { .. } | Instruction::Line { .. }
        ),
        CounterLoopRole::EntryGuard => matches!(instruction, Instruction::IsEqExact { .. }),
        CounterLoopRole::BaseCaseResult => matches!(
            instruction,
            Instruction::Move {
                dst: Register::X(0),
                ..
            }
        ),
        CounterLoopRole::BaseCaseReturn => matches!(instruction, Instruction::Return),
        CounterLoopRole::Allocate => matches!(
            instruction,
            Instruction::Allocate {
                stack_need: 2,
                live: 2
            }
        ),
        CounterLoopRole::SaveCounter => matches!(
            instruction,
            Instruction::Move {
                dst: Register::Y(0),
                ..
            }
        ),
        CounterLoopRole::SaveReference => matches!(
            instruction,
            Instruction::Move {
                dst: Register::Y(1),
                ..
            }
        ),
        CounterLoopRole::SetIndex => matches!(
            instruction,
            Instruction::Move {
                dst: Register::X(2),
                ..
            }
        ),
        CounterLoopRole::SetDelta => matches!(
            instruction,
            Instruction::Move {
                dst: Register::X(1),
                ..
            }
        ),
        CounterLoopRole::CallExt => matches!(instruction, Instruction::CallExt { arity: 3, .. }),
        CounterLoopRole::Decrement => {
            matches!(instruction, Instruction::GcBif2 { fail, live: 0, bif, a: Operand::Register(Register::Y(0)), b: Operand::Literal(value), dst: Register::X(1) } if *fail == dreamvm_ir::Label::NO_FAIL && *bif == subtract_bif && value.as_small() == Some(1))
        }
        CounterLoopRole::RestoreReference => matches!(
            instruction,
            Instruction::Move {
                src: Operand::Register(Register::Y(1)),
                dst: Register::X(0)
            }
        ),
        CounterLoopRole::Deallocate => matches!(instruction, Instruction::Deallocate { n: 2 }),
        CounterLoopRole::CallOnly => matches!(instruction, Instruction::CallOnly { arity: 2, .. }),
    }
}

fn receipt_mismatch(
    stage: &'static str,
    source_ordinal: Option<u32>,
    role: Option<CounterLoopRole>,
) -> CounterLoopLoweringError {
    CounterLoopLoweringError::ReceiptMismatch {
        stage,
        source_ordinal,
        role,
    }
}

fn source_instruction<'a>(
    module: &'a DreamModule,
    source: InstructionSource,
) -> Result<&'a Instruction, CounterLoopLoweringError> {
    module
        .instructions
        .get(source.offset.index())
        .ok_or(CounterLoopLoweringError::Semantic)
}

fn role_ordinal(
    plan: &CounterLoopPlan,
    role: CounterLoopRole,
) -> Result<usize, CounterLoopLoweringError> {
    plan.sites()
        .iter()
        .position(|site| site.role == role)
        .ok_or(CounterLoopLoweringError::Semantic)
}

fn next_block(blocks: &[Option<Block>], ordinal: usize) -> Result<Block, CounterLoopLoweringError> {
    blocks
        .get(ordinal + 1)
        .and_then(|block| *block)
        .ok_or(CounterLoopLoweringError::Semantic)
}

fn is_base_suffix_site(plan: &CounterLoopPlan, site: &CounterLoopSite) -> bool {
    let Some(base) = plan.site(CounterLoopRole::BaseCaseResult) else {
        return false;
    };
    let Some(ret) = plan.site(CounterLoopRole::BaseCaseReturn) else {
        return false;
    };
    let base_index = plan
        .sites()
        .iter()
        .position(|candidate| candidate.source == base.source);
    let ret_index = plan
        .sites()
        .iter()
        .position(|candidate| candidate.source == ret.source);
    let site_index = plan
        .sites()
        .iter()
        .position(|candidate| candidate.source == site.source);
    matches!((base_index, ret_index, site_index), (Some(base), Some(ret), Some(site)) if site >= base && site <= ret)
}

fn reload_scalars(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    geometry: CounterLoopPrefixGeometry,
    counter: Variable,
    reductions: Variable,
    steps: Variable,
    pressure: Variable,
) -> Result<[Inst; 4], CounterLoopLoweringError> {
    let small_counter = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        frame,
        geometry.small_counter as i32,
    );
    let fcalls = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame, geometry.fcalls as i32);
    let step_count = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame, geometry.steps as i32);
    let young_pressure = builder.ins().load(
        I32,
        MemFlagsData::trusted(),
        frame,
        geometry.young_pressure as i32,
    );
    builder.def_var(counter, small_counter);
    builder.def_var(reductions, fcalls);
    builder.def_var(steps, step_count);
    builder.def_var(pressure, young_pressure);
    Ok([
        value_result_inst(builder.func, small_counter).ok_or(CounterLoopLoweringError::Semantic)?,
        value_result_inst(builder.func, fcalls).ok_or(CounterLoopLoweringError::Semantic)?,
        value_result_inst(builder.func, step_count).ok_or(CounterLoopLoweringError::Semantic)?,
        value_result_inst(builder.func, young_pressure)
            .ok_or(CounterLoopLoweringError::Semantic)?,
    ])
}

fn value_result_inst(function: &cranelift_codegen::ir::Function, value: Value) -> Option<Inst> {
    match function.dfg.value_def(value) {
        ValueDef::Result(inst, _) => Some(inst),
        ValueDef::Param(_, _) | ValueDef::Union(_, _) => None,
    }
}

fn compare_immediate(
    function: &cranelift_codegen::ir::Function,
    result: Value,
    expected_condition: IntCC,
    expected_lhs: Value,
    expected_rhs: i64,
) -> bool {
    let Some(compare) = value_result_inst(function, result) else {
        return false;
    };
    let InstructionData::IntCompare { cond, .. } = function.dfg.insts[compare] else {
        return false;
    };
    let args = function.dfg.inst_args(compare);
    cond == expected_condition
        && args.len() == 2
        && args[0] == expected_lhs
        && constant_i64(function, args[1]) == Some(expected_rhs)
}

fn compare_i32_bits(
    function: &cranelift_codegen::ir::Function,
    result: Value,
    expected_condition: IntCC,
    expected_lhs: Value,
    expected_rhs: u32,
) -> bool {
    let Some(compare) = value_result_inst(function, result) else {
        return false;
    };
    let InstructionData::IntCompare { cond, .. } = function.dfg.insts[compare] else {
        return false;
    };
    let args = function.dfg.inst_args(compare);
    cond == expected_condition
        && args.len() == 2
        && args[0] == expected_lhs
        && constant_i32_bits(function, args[1]) == Some(expected_rhs)
}

// Preserve the all-ones I32 saturation sentinel as u32::MAX.
fn constant_i32_bits(function: &cranelift_codegen::ir::Function, value: Value) -> Option<u32> {
    let value = function.dfg.resolve_aliases(value);
    if function.dfg.value_type(value) != I32 {
        return None;
    }
    let inst = value_result_inst(function, value)?;
    match function.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits() as u32),
        _ => None,
    }
}

fn constant_i64(function: &cranelift_codegen::ir::Function, value: Value) -> Option<i64> {
    let value = function.dfg.resolve_aliases(value);
    let inst = value_result_inst(function, value)?;
    match function.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(
            imm.sign_extend_from_width(function.dfg.value_type(value).bits())
                .bits(),
        ),
        _ => None,
    }
}

const _: () = {
    assert!(SLOT_STEP_CAP == 500_000);
    assert!(COUNTER_BOUNDARY_ENTRY_ALLOCATE == 0);
    assert!(COUNTER_BOUNDARY_STOP_BEFORE_SOURCE == 1);
    assert!(COUNTER_BOUNDARY_CANONICAL_BASE == 2);
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use cranelift_codegen::settings;
    use cranelift_module::default_libcall_names;
    use cranelift_object::object::{
        Object as _, ObjectSection as _, ObjectSymbol as _, RelocationTarget, SymbolKind,
    };
    use cranelift_object::{ObjectBuilder, ObjectModule};
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{DreamModule, lower};
    use dreamvm_loader::parse_beam;
    use dreamvm_native_code::{
        AbiVersion, ArtifactFunctionSymbol, ArtifactKeyDigest, NativeFunctionIdentity,
        NativeFunctionRole,
    };

    use super::*;

    fn fixture() -> (DreamModule, BifTable) {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
            .expect("committed counters fixture parses");
        let module = lower(&representation, &bifs).expect("committed counters fixture lowers");
        (module, bifs)
    }

    #[test]
    fn real_counter_loop_emits_role_bound_entry_body_thunk_and_relocations() {
        let (module, bifs) = fixture();
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 2
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "add_loop")
            })
            .expect("subsys_counters contains add_loop/2");
        let subtract = bifs
            .lookup("erlang", "-", 2)
            .expect("canonical integer subtraction BIF");
        let draft = lower_counter_loop(&module, function, subtract)
            .expect("real maintained whole counter loop lowers");
        draft
            .verify_source_receipts(&module)
            .expect("actual source debits, polls, and loop receipts join");
        cranelift_codegen::verify_function(
            &draft.context.func,
            &cranelift_codegen::settings::Flags::new(settings::builder()),
        )
        .expect("actual generated loop CLIF verifies");

        let identity = function.entry.0;
        let artifact = ArtifactKeyDigest::new([0x43; 32]);
        let identities = [
            NativeFunctionIdentity::new(identity, NativeFunctionRole::ScopedCounterLoopEntry),
            NativeFunctionIdentity::new(identity, NativeFunctionRole::ScopedCounterLoopBody),
            NativeFunctionIdentity::new(
                identity,
                NativeFunctionRole::ScopedCounterLoopCallExtThunk,
            ),
        ];
        let symbols = identities
            .map(|identity| ArtifactFunctionSymbol::new(artifact, identity).linker_name());
        let isa = cranelift_native::builder()
            .expect("native test target")
            .finish(cranelift_codegen::settings::Flags::new(settings::builder()))
            .expect("native test ISA");
        let mut builder = ObjectBuilder::new(isa, "counter-loop-fixture", default_libcall_names())
            .expect("actual object builder");
        builder.per_function_section(true);
        let mut object = ObjectModule::new(builder);
        let plan = emit_prepared_counter_loop_definitions(
            &mut object,
            draft,
            &symbols[0],
            &symbols[1],
            &symbols[2],
            AbiVersion::new(3, 2),
        )
        .expect("closed selected entry, body, and CallExt thunk");
        assert_eq!(plan.entry(), 0);

        let bytes = object.finish().emit().expect("real counter object emits");
        let file = cranelift_object::object::File::parse(bytes.as_slice())
            .expect("counter object is a parseable ELF object");
        let definitions = [
            file.symbol_by_name(&symbols[0])
                .expect("entry role has one emitted object symbol"),
            file.symbol_by_name(&symbols[1])
                .expect("body role has one emitted object symbol"),
            file.symbol_by_name(&symbols[2])
                .expect("thunk role has one emitted object symbol"),
        ];
        for definition in &definitions {
            assert!(definition.is_definition());
            assert_eq!(definition.kind(), SymbolKind::Text);
        }
        assert_eq!(definitions[0].name(), Ok(symbols[0].as_str()));
        assert_eq!(definitions[1].name(), Ok(symbols[1].as_str()));
        assert_eq!(definitions[2].name(), Ok(symbols[2].as_str()));

        let mut actual_edges = BTreeSet::new();
        for (source_index, source) in definitions.iter().enumerate() {
            let section = file
                .section_by_index(source.section_index().expect("definition text section"))
                .expect("role symbol section exists");
            let source_end = source
                .address()
                .checked_add(source.size())
                .expect("symbol extent fits");
            for (offset, relocation) in section.relocations() {
                if offset < source.address() || offset >= source_end {
                    continue;
                }
                let RelocationTarget::Symbol(target_index) = relocation.target() else {
                    panic!("closed counter edge targets a symbol");
                };
                let target = file
                    .symbol_by_index(target_index)
                    .expect("local relocation target symbol exists");
                actual_edges.insert((
                    symbols[source_index].clone(),
                    target.name().expect("target symbol name").to_owned(),
                ));
            }
        }
        assert_eq!(
            actual_edges,
            BTreeSet::from([
                (symbols[0].clone(), symbols[1].clone()),
                (symbols[1].clone(), symbols[2].clone()),
            ]),
            "entry and body direct calls must resolve to their declared local roles"
        );
    }
}

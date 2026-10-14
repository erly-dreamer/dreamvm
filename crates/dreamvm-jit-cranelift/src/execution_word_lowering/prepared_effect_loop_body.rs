//! Source-ordered scalar CLIF body for a prepared BIF loop.
//!
//! The body keeps both the iteration-entry count and current Small counter in
//! SSA and leaves canonical terms and X/Y roots with the original Dispatcher.
//! All owner transitions converge
//! on one body-to-boundary call. The object emitter rewrites that placeholder
//! to the local boundary thunk, which owns the runtime function-pointer call.

use std::collections::BTreeMap;
use std::mem::offset_of;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{AbiParam, Block, Inst, InstBuilder, MemFlagsData, Signature, Value};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use dreamvm_interp::{CostModel, StandardCost};
use dreamvm_ir::{FrameState, Instruction, Operand, Register};
use dreamvm_native_statepoint::{
    PreparedEffectLoopGuard, PreparedEffectLoopOperation, PreparedEffectLoopPlan,
    PreparedEffectLoopTarget, PreparedEffectLoopValue,
};
use dreamvm_term::fixnum::FIXNUM_MIN;

use super::prepared_effect_loop::{
    PreparedEffectLoopDraft, PreparedEffectLoopFramePrefix, PreparedEffectLoopRuntimePrefix,
};

/// Callout kinds carried in `PreparedEffectLoopFramePrefix::callout_kind`.
/// These values are private to ABI 2.1 and consumed by the typed interpreter
/// bridge, never by a generic source-operation dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum PreparedEffectLoopCalloutKind {
    /// Perform the planned canonical CallExt and prepared BIF effect.
    Effect = 1,
    /// Re-enter the already-paid Allocate source after an exact capacity miss.
    AllocateMiss = 2,
    /// Execute the exact source self-tail transfer and continue if accepted.
    TailTransfer = 3,
    /// Retire before an instruction, observer, epoch, or arithmetic boundary.
    BeforeInstruction = 4,
    /// Publish the original budget or pressure yield at this source.
    BudgetYield = 5,
}

/// Zero means internal continuation. Nonzero values preserve the owner's
/// typed pending, handoff, and retirement result in the invocation custody.
pub(crate) const PREPARED_EFFECT_LOOP_CONTINUE: u32 = 0;

const CALLBACK_PROTOCOL_FAILURE: u32 = u32::MAX;
const SLOT_STEP_CAP: u32 = 500_000;

#[derive(Debug, Clone, Copy)]
struct BodyVars {
    /// Function argument value at the current iteration entry. It stays
    /// unchanged across the decrement source so aliases of the old count keep
    /// their source meaning.
    entry_count: Variable,
    /// Current loop control count, updated by the proven SmallSubtract.
    counter: Variable,
    fcalls: Variable,
    steps: Variable,
}

/// Actual source-derived body CFG, ready for its one local boundary call.
pub(crate) struct PreparedEffectLoopBodyDraft {
    pub(crate) context: Context,
    pub(crate) source_blocks: Vec<Block>,
    /// The one placeholder indirect call rewritten to the local boundary thunk.
    pub(crate) boundary_call: Inst,
}

/// Entry wrapper with the product graph's one direct local body edge.
pub(crate) struct PreparedEffectLoopEntryDraft {
    pub(crate) context: Context,
    pub(crate) body_call: Inst,
}

/// Local boundary thunk. The one indirect call that reaches Rust is confined
/// to this definition rather than repeated from the generated body.
pub(crate) struct PreparedEffectLoopBoundaryDraft {
    pub(crate) context: Context,
    pub(crate) callout_call: Inst,
}

pub(crate) fn lower_prepared_effect_loop_entry() -> PreparedEffectLoopEntryDraft {
    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry).to_vec();
    let placeholder = builder.ins().iconst(I64, 0);
    let body_signature = builder.func.import_signature({
        let mut signature = Signature::new(CallConv::SystemV);
        signature.params.extend([AbiParam::new(I64); 3]);
        signature.returns.push(AbiParam::new(I32));
        signature
    });
    let body_call = builder
        .ins()
        .call_indirect(body_signature, placeholder, &params);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    PreparedEffectLoopEntryDraft { context, body_call }
}

pub(crate) fn lower_prepared_effect_loop_boundary() -> PreparedEffectLoopBoundaryDraft {
    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 2]);
    context.func.signature.returns.push(AbiParam::new(I32));

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry);
    let runtime = params[0];
    let frame = params[1];
    let callout = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, callout) as i32,
    );
    let callout_signature = builder.func.import_signature({
        let mut signature = Signature::new(CallConv::SystemV);
        signature.params.push(AbiParam::new(I64));
        signature.returns.push(AbiParam::new(I32));
        signature
    });
    let callout_call = builder
        .ins()
        .call_indirect(callout_signature, callout, &[frame]);
    let result = builder.inst_results(callout_call)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    PreparedEffectLoopBoundaryDraft {
        context,
        callout_call,
    }
}

/// Lower the exact bound plan into scalar CLIF blocks.
///
/// Every branch follows a sealed source target. Each exact instruction was
/// copied from the bound execution IR during admission; the plan's operation
/// class alone is never used to synthesize an instruction.
pub(crate) fn lower_prepared_effect_loop_body(
    draft: &PreparedEffectLoopDraft,
) -> Result<PreparedEffectLoopBodyDraft, PreparedEffectLoopBodyError> {
    let plan = draft.plan();
    if plan.sites().is_empty()
        || draft.instructions().len() != plan.sites().len()
        || plan
            .sites()
            .iter()
            .enumerate()
            .any(|(ordinal, site)| usize::try_from(site.ordinal).ok() != Some(ordinal))
    {
        return Err(PreparedEffectLoopBodyError::Binding);
    }

    let mut resolved = Vec::new();
    resolved
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| PreparedEffectLoopBodyError::Storage)?;
    for (site, (source, instruction)) in plan.sites().iter().zip(draft.instructions()) {
        if site.source != *source {
            return Err(PreparedEffectLoopBodyError::Binding);
        }
        if !matches_source(site.operation, instruction) {
            return Err(PreparedEffectLoopBodyError::Binding);
        }
        resolved.push(instruction);
    }

    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry);
    let runtime = params[0];
    let _code = params[1];
    let frame = params[2];

    let mut source_blocks = Vec::new();
    source_blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| PreparedEffectLoopBodyError::Storage)?;
    for _ in plan.sites() {
        source_blocks.push(builder.create_block());
    }
    let by_ordinal: BTreeMap<u32, Block> = plan
        .sites()
        .iter()
        .zip(&source_blocks)
        .map(|(site, &block)| (site.ordinal, block))
        .collect();

    let vars = BodyVars {
        entry_count: builder.declare_var(I64),
        counter: builder.declare_var(I64),
        fcalls: builder.declare_var(I32),
        steps: builder.declare_var(I32),
    };
    reload_body_vars(&mut builder, frame, vars);
    let first_entry_count = builder.use_var(vars.counter);
    builder.def_var(vars.entry_count, first_entry_count);

    // Entry is accepted only from the plan's unpaid cold source and a receipt
    // whose before/after dispatcher counts are identical.
    let entry_ordinal = load_frame_i32(
        &mut builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, source_ordinal),
    );
    let expected_entry = i32_const(&mut builder, i64::from(plan.entry()));
    let entry_matches = builder
        .ins()
        .icmp(IntCC::Equal, entry_ordinal, expected_entry);
    let paid_debit = load_frame_i32(
        &mut builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, paid_debit),
    );
    let unpaid = builder.ins().icmp_imm(IntCC::Equal, paid_debit, 0);
    let steps_before = load_frame_i32(
        &mut builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, slot_steps_before),
    );
    let steps_after = load_frame_i32(
        &mut builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, slot_steps),
    );
    let steps_equal = builder.ins().icmp(IntCC::Equal, steps_before, steps_after);
    let entry_valid = builder.ins().band(entry_matches, unpaid);
    let entry_valid = builder.ins().band(entry_valid, steps_equal);
    let entry_ok = builder.create_block();
    let refused = builder.create_block();
    builder.ins().brif(entry_valid, entry_ok, &[], refused, &[]);
    builder.switch_to_block(entry_ok);
    let entry_block = *by_ordinal
        .get(&plan.entry())
        .ok_or(PreparedEffectLoopBodyError::Binding)?;
    builder.ins().jump(entry_block, &[]);

    let gateway = builder.create_block();
    for (site, instruction) in plan.sites().iter().zip(&resolved) {
        let block = *by_ordinal
            .get(&site.ordinal)
            .ok_or(PreparedEffectLoopBodyError::Binding)?;
        builder.switch_to_block(block);

        emit_source_charge(&mut builder, frame, vars, site, instruction)?;
        let budget_block = builder.create_block();
        let operation_block = builder.create_block();
        let fcalls_now = builder.use_var(vars.fcalls);
        let steps_now = builder.use_var(vars.steps);
        let pressure = load_frame_i32(
            &mut builder,
            frame,
            offset_of!(PreparedEffectLoopFramePrefix, young_pressure),
        );
        let yield_enabled = load_frame_i32(
            &mut builder,
            frame,
            offset_of!(PreparedEffectLoopFramePrefix, yield_enabled),
        );
        let spent = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, fcalls_now, 0);
        let step_limit = builder.ins().icmp_imm(
            IntCC::UnsignedGreaterThanOrEqual,
            steps_now,
            i64::from(SLOT_STEP_CAP),
        );
        let pressure_set = builder.ins().icmp_imm(IntCC::NotEqual, pressure, 0);
        let spent_or_capped = builder.ins().bor(spent, step_limit);
        let would_yield = builder.ins().bor(spent_or_capped, pressure_set);
        let is_preemptible = builder.ins().icmp_imm(IntCC::NotEqual, yield_enabled, 0);
        let must_yield = builder.ins().band(would_yield, is_preemptible);
        builder
            .ins()
            .brif(must_yield, budget_block, &[], operation_block, &[]);

        // Dispatcher pays the opcode and counts the attempt before this poll.
        // The owner callback retains the exact source and paid debit.
        builder.switch_to_block(budget_block);
        request_callout(
            &mut builder,
            frame,
            site.ordinal,
            StandardCost::cost(instruction),
            encode_frame(site.pre_frame),
            None,
            PreparedEffectLoopCalloutKind::BudgetYield,
            gateway,
        );

        builder.switch_to_block(operation_block);
        emit_generation_guard(
            &mut builder,
            runtime,
            frame,
            site.ordinal,
            StandardCost::cost(instruction),
            site.pre_frame,
            None,
            gateway,
        );

        match instruction {
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::Move { .. }
            | Instruction::Jump { .. } => emit_target_or_retire(
                &mut builder,
                site.success,
                &by_ordinal,
                gateway,
                frame,
                site.ordinal,
                StandardCost::cost(instruction),
                encode_frame(site.pre_frame),
                None,
            )?,
            Instruction::Allocate { stack_need, live } => emit_allocate(
                &mut builder,
                frame,
                site.ordinal,
                StandardCost::cost(instruction),
                *stack_need,
                *live,
                site.success,
                &by_ordinal,
                gateway,
            )?,
            Instruction::CallExt { .. } => request_callout(
                &mut builder,
                frame,
                site.ordinal,
                StandardCost::cost(instruction),
                encode_frame(site.pre_frame),
                None,
                PreparedEffectLoopCalloutKind::Effect,
                gateway,
            ),
            Instruction::GcBif2 { a, b, dst, .. } => emit_small_decrement(
                &mut builder,
                frame,
                vars,
                plan,
                site.ordinal,
                site.pre_frame,
                StandardCost::cost(instruction),
                a,
                b,
                *dst,
                site.success,
                &by_ordinal,
                gateway,
            )?,
            Instruction::Deallocate { .. } => {
                if let Some(PreparedEffectLoopTarget::Site(target)) = site.success {
                    let no_frame = i32_const(&mut builder, 0);
                    builder.ins().store(
                        MemFlagsData::trusted(),
                        no_frame,
                        frame,
                        offset_of!(PreparedEffectLoopFramePrefix, logical_frame) as i32,
                    );
                    let target = *by_ordinal
                        .get(&target)
                        .ok_or(PreparedEffectLoopBodyError::Binding)?;
                    builder.ins().jump(target, &[]);
                } else {
                    request_callout(
                        &mut builder,
                        frame,
                        site.ordinal,
                        StandardCost::cost(instruction),
                        encode_frame(site.pre_frame),
                        None,
                        PreparedEffectLoopCalloutKind::BeforeInstruction,
                        gateway,
                    );
                }
            }
            Instruction::CallOnly { .. } => request_callout(
                &mut builder,
                frame,
                site.ordinal,
                StandardCost::cost(instruction),
                encode_frame(site.pre_frame),
                None,
                PreparedEffectLoopCalloutKind::TailTransfer,
                gateway,
            ),
            Instruction::Return => request_callout(
                &mut builder,
                frame,
                site.ordinal,
                StandardCost::cost(instruction),
                encode_frame(site.pre_frame),
                None,
                PreparedEffectLoopCalloutKind::BeforeInstruction,
                gateway,
            ),
            Instruction::IsInteger { src, .. } => {
                let value = scalar_for_operand(plan, site.ordinal, src, &mut builder, vars)?;
                let is_small_integer = match value {
                    ScalarValue::Small(_) | ScalarValue::Counter(_) => i32_const(&mut builder, 1),
                };
                let succeeds = builder.ins().icmp_imm(IntCC::NotEqual, is_small_integer, 0);
                branch_guard(
                    &mut builder,
                    succeeds,
                    site.success,
                    site.failure,
                    &by_ordinal,
                    frame,
                    site.ordinal,
                    StandardCost::cost(instruction),
                    site.pre_frame,
                    None,
                    gateway,
                )?;
            }
            Instruction::IsEqExact { a, b, .. }
            | Instruction::IsGe { a, b, .. }
            | Instruction::IsLt { a, b, .. } => {
                let left = scalar_for_operand(plan, site.ordinal, a, &mut builder, vars)?;
                let right = scalar_for_operand(plan, site.ordinal, b, &mut builder, vars)?;
                let left = left.value(&mut builder);
                let right = right.value(&mut builder);
                let condition = match instruction {
                    Instruction::IsEqExact { .. } => IntCC::Equal,
                    Instruction::IsGe { .. } => IntCC::SignedGreaterThanOrEqual,
                    Instruction::IsLt { .. } => IntCC::SignedLessThan,
                    _ => return Err(PreparedEffectLoopBodyError::Binding),
                };
                let succeeds = builder.ins().icmp(condition, left, right);
                branch_guard(
                    &mut builder,
                    succeeds,
                    site.success,
                    site.failure,
                    &by_ordinal,
                    frame,
                    site.ordinal,
                    StandardCost::cost(instruction),
                    site.pre_frame,
                    None,
                    gateway,
                )?;
            }
            _ => return Err(PreparedEffectLoopBodyError::Unsupported),
        }
    }

    // This is the only dynamic call edge emitted by the body. The object
    // emitter rewrites it to a direct relocation to the local boundary thunk.
    builder.switch_to_block(gateway);
    let placeholder = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, callout) as i32,
    );
    let boundary_signature = builder.func.import_signature({
        let mut signature = Signature::new(CallConv::SystemV);
        signature.params.extend([AbiParam::new(I64); 2]);
        signature.returns.push(AbiParam::new(I32));
        signature
    });
    let boundary_call =
        builder
            .ins()
            .call_indirect(boundary_signature, placeholder, &[runtime, frame]);
    let status = builder.inst_results(boundary_call)[0];
    emit_gateway_continuations(&mut builder, plan, &by_ordinal, frame, vars, status)?;

    builder.switch_to_block(refused);
    let refused_status = i32_const(&mut builder, i64::from(CALLBACK_PROTOCOL_FAILURE));
    builder.ins().return_(&[refused_status]);
    builder.seal_all_blocks();
    builder.finalize();

    Ok(PreparedEffectLoopBodyDraft {
        context,
        source_blocks,
        boundary_call,
    })
}

#[derive(Clone, Copy)]
enum ScalarValue {
    Small(i64),
    Counter(Value),
}

impl ScalarValue {
    fn value(self, builder: &mut FunctionBuilder<'_>) -> Value {
        match self {
            Self::Small(value) => i64_const(builder, value),
            Self::Counter(value) => value,
        }
    }
}

fn scalar_for_operand(
    plan: &PreparedEffectLoopPlan,
    ordinal: u32,
    operand: &Operand,
    builder: &mut FunctionBuilder<'_>,
    vars: BodyVars,
) -> Result<ScalarValue, PreparedEffectLoopBodyError> {
    let site = plan
        .sites()
        .get(ordinal as usize)
        .filter(|site| site.ordinal == ordinal)
        .ok_or(PreparedEffectLoopBodyError::Binding)?;
    let role = match operand {
        Operand::Register(register) => site
            .registers_before
            .value(*register)
            .ok_or(PreparedEffectLoopBodyError::Unsupported)?,
        Operand::Literal(module_value) => match **module_value {
            dreamvm_ir::ModuleValue::Small(value) => PreparedEffectLoopValue::Small(value),
            _ => return Err(PreparedEffectLoopBodyError::Unsupported),
        },
    };
    match role {
        PreparedEffectLoopValue::Small(value) => Ok(ScalarValue::Small(value)),
        PreparedEffectLoopValue::Argument(argument) if argument == plan.shape().count_argument => {
            Ok(ScalarValue::Counter(builder.use_var(vars.entry_count)))
        }
        PreparedEffectLoopValue::CounterMinusOne(argument)
            if argument == plan.shape().count_argument =>
        {
            Ok(ScalarValue::Counter(builder.use_var(vars.counter)))
        }
        _ => Err(PreparedEffectLoopBodyError::Unsupported),
    }
}

fn emit_source_charge(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    vars: BodyVars,
    site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    instruction: &Instruction,
) -> Result<(), PreparedEffectLoopBodyError> {
    let cost = dreamvm_interp::StandardCost::cost(instruction);
    let fcalls_before = builder.use_var(vars.fcalls);
    let steps_before = builder.use_var(vars.steps);
    let fcalls_after = if cost == 0 {
        fcalls_before
    } else {
        let debit = i32::try_from(cost).map_err(|_| PreparedEffectLoopBodyError::Unsupported)?;
        let negative_debit = i32_const(builder, -i64::from(debit));
        let wrapped = builder.ins().iadd(fcalls_before, negative_debit);
        let floor = i32_const(builder, i64::from(i32::MIN));
        let underflow_at = i32_const(builder, i64::from(i32::MIN.saturating_add(debit)));
        let underflow = builder
            .ins()
            .icmp(IntCC::SignedLessThan, fcalls_before, underflow_at);
        builder.ins().select(underflow, floor, wrapped)
    };
    let one = i32_const(builder, 1);
    let steps_after = saturating_uadd_i32(builder, steps_before, one);
    builder.def_var(vars.fcalls, fcalls_after);
    builder.def_var(vars.steps, steps_after);
    builder.ins().store(
        MemFlagsData::trusted(),
        fcalls_after,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, fcalls) as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        steps_before,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, slot_steps_before) as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        steps_after,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, slot_steps) as i32,
    );
    let source = i32_const(builder, i64::from(site.ordinal));
    builder.ins().store(
        MemFlagsData::trusted(),
        source,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, source_ordinal) as i32,
    );
    let debit = i32_const(builder, i64::from(cost));
    builder.ins().store(
        MemFlagsData::trusted(),
        debit,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, paid_debit) as i32,
    );
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "keep the source receipt fields explicit beside the generated generation guard"
)]
fn emit_generation_guard(
    builder: &mut FunctionBuilder<'_>,
    runtime: Value,
    frame: Value,
    ordinal: u32,
    debit: u32,
    frame_state: FrameState,
    gc_live: Option<u16>,
    gateway: Block,
) {
    let epoch_pointer = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, code_epoch) as i32,
    );
    let trace_pointer = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, trace_generation) as i32,
    );
    let current_epoch = builder
        .ins()
        .atomic_load(I64, MemFlagsData::trusted(), epoch_pointer);
    let current_trace = builder
        .ins()
        .atomic_load(I64, MemFlagsData::trusted(), trace_pointer);
    let expected_epoch = load_frame_i64(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, expected_code_epoch),
    );
    let expected_trace = load_frame_i64(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, expected_trace_generation),
    );
    let epoch_changed = builder
        .ins()
        .icmp(IntCC::NotEqual, current_epoch, expected_epoch);
    let trace_changed = builder
        .ins()
        .icmp(IntCC::NotEqual, current_trace, expected_trace);
    let changed = builder.ins().bor(epoch_changed, trace_changed);
    let retire = builder.create_block();
    let continue_block = builder.create_block();
    builder
        .ins()
        .brif(changed, retire, &[], continue_block, &[]);
    builder.switch_to_block(retire);
    request_callout(
        builder,
        frame,
        ordinal,
        debit,
        encode_frame(frame_state),
        gc_live,
        PreparedEffectLoopCalloutKind::BeforeInstruction,
        gateway,
    );
    builder.switch_to_block(continue_block);
}

#[expect(
    clippy::too_many_arguments,
    reason = "keep source allocation operands and control-flow targets explicit during lowering"
)]
fn emit_allocate(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    ordinal: u32,
    debit: u32,
    slots: u16,
    live: u16,
    success: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    gateway: Block,
) -> Result<(), PreparedEffectLoopBodyError> {
    // This source publishes gc_live before asking the original capacity
    // predicate. The frame remains logically closed until that predicate
    // succeeds or the exact owner callback performs the already-paid source.
    let live_value = i32_const(builder, i64::from(live));
    builder.ins().store(
        MemFlagsData::trusted(),
        live_value,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, gc_live) as i32,
    );
    let cap = load_frame_i64(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, capacity_words),
    );
    let occupied = load_frame_i64(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, occupied_words),
    );
    let base_stack = load_frame_i64(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, base_stack_words),
    );
    let source_words = i64_const(builder, i64::from(slots) + 1);
    let reserved_words = i64_const(builder, 1);
    let stack_and_source = saturating_uadd_i64(builder, base_stack, source_words);
    let stack_and_reserved = saturating_uadd_i64(builder, stack_and_source, reserved_words);
    let total = saturating_uadd_i64(builder, occupied, stack_and_reserved);
    let unlimited = builder.ins().icmp_imm(IntCC::Equal, cap, 0);
    let within_capacity = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, total, cap);
    let fits = builder.ins().bor(unlimited, within_capacity);
    let miss = builder.create_block();
    let success_block = builder.create_block();
    builder.ins().brif(fits, success_block, &[], miss, &[]);

    builder.switch_to_block(miss);
    let no_frame = i32_const(builder, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        no_frame,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, logical_frame) as i32,
    );
    request_callout(
        builder,
        frame,
        ordinal,
        debit,
        encode_frame(FrameState::NoFrame),
        Some(live),
        PreparedEffectLoopCalloutKind::AllocateMiss,
        gateway,
    );

    builder.switch_to_block(success_block);
    let open_frame = i32_const(builder, encode_frame(FrameState::Open { slots }) as i64);
    builder.ins().store(
        MemFlagsData::trusted(),
        open_frame,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, logical_frame) as i32,
    );
    let Some(PreparedEffectLoopTarget::Site(target)) = success else {
        return Err(PreparedEffectLoopBodyError::Unsupported);
    };
    let target = *blocks
        .get(&target)
        .ok_or(PreparedEffectLoopBodyError::Binding)?;
    builder.ins().jump(target, &[]);
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "keep validated IR operands, source receipt and generated control-flow targets separate"
)]
fn emit_small_decrement(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    vars: BodyVars,
    plan: &PreparedEffectLoopPlan,
    ordinal: u32,
    frame_state: FrameState,
    debit: u32,
    left: &Operand,
    right: &Operand,
    destination: Register,
    success: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    gateway: Block,
) -> Result<(), PreparedEffectLoopBodyError> {
    if !matches!(destination, Register::X(_))
        || !matches!(
            scalar_for_operand(plan, ordinal, left, builder, vars)?,
            ScalarValue::Counter(_)
        )
        || !matches!(
            scalar_for_operand(plan, ordinal, right, builder, vars)?,
            ScalarValue::Small(1)
        )
    {
        return Err(PreparedEffectLoopBodyError::Unsupported);
    }
    let counter = builder.use_var(vars.counter);
    let no_overflow = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThan, counter, FIXNUM_MIN);
    let safe = builder.create_block();
    let overflow = builder.create_block();
    builder.ins().brif(no_overflow, safe, &[], overflow, &[]);
    builder.switch_to_block(overflow);
    request_callout(
        builder,
        frame,
        ordinal,
        debit,
        encode_frame(frame_state),
        None,
        PreparedEffectLoopCalloutKind::BeforeInstruction,
        gateway,
    );
    builder.switch_to_block(safe);
    let one = i64_const(builder, 1);
    let decremented = builder.ins().isub(counter, one);
    builder.def_var(vars.counter, decremented);
    builder.ins().store(
        MemFlagsData::trusted(),
        decremented,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, counter) as i32,
    );
    emit_target_or_retire(
        builder,
        success,
        blocks,
        gateway,
        frame,
        ordinal,
        debit,
        encode_frame(frame_state),
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "keep both guard targets and the paid source receipt explicit during lowering"
)]
fn branch_guard(
    builder: &mut FunctionBuilder<'_>,
    succeeds: Value,
    success: Option<PreparedEffectLoopTarget>,
    failure: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    frame: Value,
    ordinal: u32,
    debit: u32,
    frame_state: FrameState,
    gc_live: Option<u16>,
    gateway: Block,
) -> Result<(), PreparedEffectLoopBodyError> {
    let success_block = target_or_exit_block(builder, success, blocks)?;
    let failure_block = target_or_exit_block(builder, failure, blocks)?;
    builder
        .ins()
        .brif(succeeds, success_block, &[], failure_block, &[]);
    if !matches!(success, Some(PreparedEffectLoopTarget::Site(_))) {
        builder.switch_to_block(success_block);
        request_callout(
            builder,
            frame,
            ordinal,
            debit,
            encode_frame(frame_state),
            gc_live,
            PreparedEffectLoopCalloutKind::BeforeInstruction,
            gateway,
        );
    }
    if !matches!(failure, Some(PreparedEffectLoopTarget::Site(_))) {
        builder.switch_to_block(failure_block);
        request_callout(
            builder,
            frame,
            ordinal,
            debit,
            encode_frame(frame_state),
            gc_live,
            PreparedEffectLoopCalloutKind::BeforeInstruction,
            gateway,
        );
    }
    Ok(())
}

fn target_or_exit_block(
    builder: &mut FunctionBuilder<'_>,
    target: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
) -> Result<Block, PreparedEffectLoopBodyError> {
    match target {
        Some(PreparedEffectLoopTarget::Site(ordinal)) => blocks
            .get(&ordinal)
            .copied()
            .ok_or(PreparedEffectLoopBodyError::Binding),
        Some(PreparedEffectLoopTarget::OriginalExit) | None => Ok(builder.create_block()),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "keep successor binding and retirement receipt fields explicit during lowering"
)]
fn emit_target_or_retire(
    builder: &mut FunctionBuilder<'_>,
    target: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    gateway: Block,
    frame: Value,
    ordinal: u32,
    debit: u32,
    frame_state: u32,
    gc_live: Option<u16>,
) -> Result<(), PreparedEffectLoopBodyError> {
    match target {
        Some(PreparedEffectLoopTarget::Site(ordinal)) => {
            let target = *blocks
                .get(&ordinal)
                .ok_or(PreparedEffectLoopBodyError::Binding)?;
            builder.ins().jump(target, &[]);
        }
        Some(PreparedEffectLoopTarget::OriginalExit) | None => request_callout(
            builder,
            frame,
            ordinal,
            debit,
            frame_state,
            gc_live,
            PreparedEffectLoopCalloutKind::BeforeInstruction,
            gateway,
        ),
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "publish the explicit ABI receipt fields before entering the shared callout gateway"
)]
fn request_callout(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    ordinal: u32,
    debit: u32,
    logical_frame: u32,
    gc_live: Option<u16>,
    kind: PreparedEffectLoopCalloutKind,
    gateway: Block,
) {
    for (offset, raw) in [
        (
            offset_of!(PreparedEffectLoopFramePrefix, source_ordinal),
            ordinal,
        ),
        (offset_of!(PreparedEffectLoopFramePrefix, paid_debit), debit),
        (
            offset_of!(PreparedEffectLoopFramePrefix, logical_frame),
            logical_frame,
        ),
        (
            offset_of!(PreparedEffectLoopFramePrefix, callout_kind),
            kind as u32,
        ),
    ] {
        let value = i32_const(builder, i64::from(raw));
        builder
            .ins()
            .store(MemFlagsData::trusted(), value, frame, offset as i32);
    }
    if let Some(live) = gc_live {
        let value = i32_const(builder, i64::from(live));
        builder.ins().store(
            MemFlagsData::trusted(),
            value,
            frame,
            offset_of!(PreparedEffectLoopFramePrefix, gc_live) as i32,
        );
    }
    builder.ins().jump(gateway, &[]);
}

fn emit_gateway_continuations(
    builder: &mut FunctionBuilder<'_>,
    plan: &PreparedEffectLoopPlan,
    blocks: &BTreeMap<u32, Block>,
    frame: Value,
    vars: BodyVars,
    status: Value,
) -> Result<(), PreparedEffectLoopBodyError> {
    let return_status = builder.create_block();
    let continue_route = builder.create_block();
    let terminal = builder.ins().icmp_imm(IntCC::NotEqual, status, 0);
    builder
        .ins()
        .brif(terminal, return_status, &[], continue_route, &[]);
    builder.switch_to_block(return_status);
    builder.ins().return_(&[status]);
    builder.switch_to_block(continue_route);

    let ordinal = load_frame_i32(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, source_ordinal),
    );
    let kind = load_frame_i32(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, callout_kind),
    );

    let shape = plan.shape();
    let routes = [
        (
            shape.effect_call,
            PreparedEffectLoopCalloutKind::Effect,
            None,
        ),
        (
            shape.allocate,
            PreparedEffectLoopCalloutKind::AllocateMiss,
            None,
        ),
        (
            shape.backedge,
            PreparedEffectLoopCalloutKind::TailTransfer,
            Some(plan.entry()),
        ),
    ];
    let mut route_block = continue_route;
    for (route_index, (site_ordinal, callout_kind, forced_successor)) in
        routes.into_iter().enumerate()
    {
        let site = plan
            .sites()
            .get(site_ordinal as usize)
            .filter(|site| site.ordinal == site_ordinal)
            .ok_or(PreparedEffectLoopBodyError::Binding)?;
        let successor_ordinal = match forced_successor {
            Some(successor) => successor,
            None => match site.success {
                Some(PreparedEffectLoopTarget::Site(successor)) => successor,
                _ => return Err(PreparedEffectLoopBodyError::Binding),
            },
        };
        let successor = *blocks
            .get(&successor_ordinal)
            .ok_or(PreparedEffectLoopBodyError::Binding)?;

        if route_index != 0 {
            builder.switch_to_block(route_block);
        }
        let ordinal_matches =
            builder
                .ins()
                .icmp_imm(IntCC::Equal, ordinal, i64::from(site_ordinal));
        let kind_matches =
            builder
                .ins()
                .icmp_imm(IntCC::Equal, kind, i64::from(callout_kind as u32));
        let matches = builder.ins().band(ordinal_matches, kind_matches);
        let matched = builder.create_block();
        let next_route = builder.create_block();
        builder.ins().brif(matches, matched, &[], next_route, &[]);
        builder.switch_to_block(matched);
        reload_body_vars(builder, frame, vars);
        if callout_kind == PreparedEffectLoopCalloutKind::TailTransfer {
            // The original CallOnly has installed the next iteration's
            // canonical X arguments. Its transferred count is the current
            // post-decrement value, which becomes the next entry argument.
            let next_entry_count = builder.use_var(vars.counter);
            builder.def_var(vars.entry_count, next_entry_count);
        }
        builder.ins().jump(successor, &[]);
        route_block = next_route;
    }

    builder.switch_to_block(route_block);
    let failure = i32_const(builder, i64::from(CALLBACK_PROTOCOL_FAILURE));
    builder.ins().return_(&[failure]);
    Ok(())
}

fn reload_body_vars(builder: &mut FunctionBuilder<'_>, frame: Value, vars: BodyVars) {
    let counter = load_frame_i64(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, counter),
    );
    let fcalls = load_frame_i32(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, fcalls),
    );
    let steps = load_frame_i32(
        builder,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, slot_steps),
    );
    builder.def_var(vars.counter, counter);
    builder.def_var(vars.fcalls, fcalls);
    builder.def_var(vars.steps, steps);
}

fn encode_frame(frame: FrameState) -> u32 {
    match frame {
        FrameState::NoFrame => 0,
        FrameState::Open { slots } => u32::from(slots),
    }
}

fn load_frame_i32(builder: &mut FunctionBuilder<'_>, frame: Value, offset: usize) -> Value {
    builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame, offset as i32)
}

fn load_frame_i64(builder: &mut FunctionBuilder<'_>, frame: Value, offset: usize) -> Value {
    builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame, offset as i32)
}

fn i32_const(builder: &mut FunctionBuilder<'_>, value: i64) -> Value {
    builder.ins().iconst(I32, value)
}

fn i64_const(builder: &mut FunctionBuilder<'_>, value: i64) -> Value {
    builder.ins().iconst(I64, value)
}

fn saturating_uadd_i32(builder: &mut FunctionBuilder<'_>, left: Value, right: Value) -> Value {
    let wrapped = builder.ins().iadd(left, right);
    let overflow = builder.ins().icmp(IntCC::UnsignedLessThan, wrapped, left);
    let max = i32_const(builder, -1);
    builder.ins().select(overflow, max, wrapped)
}

fn saturating_uadd_i64(builder: &mut FunctionBuilder<'_>, left: Value, right: Value) -> Value {
    let wrapped = builder.ins().iadd(left, right);
    let overflow = builder.ins().icmp(IntCC::UnsignedLessThan, wrapped, left);
    let max = i64_const(builder, -1);
    builder.ins().select(overflow, max, wrapped)
}

fn matches_source(operation: PreparedEffectLoopOperation, instruction: &Instruction) -> bool {
    use Instruction as I;
    use PreparedEffectLoopOperation as O;
    matches!(
        (operation, instruction),
        (
            O::Marker,
            I::FuncInfo { .. } | I::Label { .. } | I::Line { .. } | I::DebugLine { .. }
        ) | (O::Move, I::Move { .. })
            | (
                O::Guard(PreparedEffectLoopGuard::IsEqExact),
                I::IsEqExact { .. }
            )
            | (
                O::Guard(PreparedEffectLoopGuard::IsInteger),
                I::IsInteger { .. }
            )
            | (O::Guard(PreparedEffectLoopGuard::IsGe), I::IsGe { .. })
            | (O::Guard(PreparedEffectLoopGuard::IsLt), I::IsLt { .. })
            | (O::Allocate, I::Allocate { .. })
            | (O::CallExt, I::CallExt { .. })
            | (O::SmallSubtract, I::GcBif2 { .. })
            | (O::Deallocate, I::Deallocate { .. })
            | (O::CallOnly, I::CallOnly { .. })
            | (O::Return, I::Return)
            | (O::Jump, I::Jump { .. })
    )
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PreparedEffectLoopBodyError {
    #[error("prepared-effect body could not bind the exact source graph")]
    Binding,
    #[error("prepared-effect body source operation has no scalar lowering")]
    Unsupported,
    #[error("prepared-effect body exceeded bounded compiler storage")]
    Storage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::ir::Opcode;
    use cranelift_codegen::settings;
    use cranelift_module::{Linkage, Module, default_libcall_names};
    use cranelift_object::{ObjectBuilder, ObjectModule};
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;

    #[test]
    fn real_counter_prepared_effect_loop_verifies_and_emits_all_three_functions() {
        let bifs = BifTable::new();
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
            .expect("committed pinned counter BEAM fixture");
        let module = lower(&representation, &bifs).expect("counter fixture lowering");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 2
                    && module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "add_loop")
            })
            .expect("counter loop function");
        let source = super::super::prepared_effect_loop::PreparedEffectLoopDraft::prepare(
            &module, function, &bifs,
        )
        .expect("actual source-derived counter loop");
        let plan = source.plan();
        assert_eq!(plan.call_target().module(), "counters");
        assert_eq!(plan.call_target().function(), "add");
        assert_eq!(plan.call_target().arity(), 3);
        assert!(matches!(
            plan.sites()[plan.shape().effect_call as usize].operation,
            PreparedEffectLoopOperation::CallExt
        ));

        let body =
            lower_prepared_effect_loop_body(&source).expect("source-bound scalar loop lowering");
        let entry = lower_prepared_effect_loop_entry();
        let boundary = lower_prepared_effect_loop_boundary();
        let flags = settings::Flags::new(settings::builder());
        for context in [&body.context, &entry.context, &boundary.context] {
            cranelift_codegen::verify_function(&context.func, &flags)
                .expect("prepared loop CLIF verifies before object emission");
        }
        let count_indirect = |context: &Context| {
            context
                .func
                .layout
                .blocks()
                .flat_map(|block| context.func.layout.block_insts(block))
                .filter(|instruction| {
                    context.func.dfg.insts[*instruction].opcode() == Opcode::CallIndirect
                })
                .count()
        };
        assert_eq!(
            count_indirect(&body.context),
            1,
            "body has one gateway edge"
        );
        assert_eq!(
            count_indirect(&entry.context),
            1,
            "entry has one local-edge placeholder"
        );
        assert_eq!(
            count_indirect(&boundary.context),
            1,
            "thunk owns the Rust callback edge"
        );

        let isa = cranelift_native::builder()
            .expect("supported fixture target")
            .finish(flags)
            .expect("native fixture ISA");
        let mut object = ObjectModule::new(
            ObjectBuilder::new(isa, "prepared-effect-loop", default_libcall_names())
                .expect("object backend"),
        );
        let mut body_context = body.context;
        let mut entry_context = entry.context;
        let mut boundary_context = boundary.context;
        for (name, context) in [
            ("prepared_effect_loop_body", &mut body_context),
            ("prepared_effect_loop_entry", &mut entry_context),
            ("prepared_effect_loop_boundary", &mut boundary_context),
        ] {
            let function_id = object
                .declare_function(name, Linkage::Local, &context.func.signature)
                .expect("closed local function declaration");
            object
                .define_function(function_id, context)
                .expect("actual native code generation");
        }
        let bytes = object.finish().emit().expect("actual object emission");
        assert!(!bytes.is_empty(), "fixture machine object is nonempty");
    }
}

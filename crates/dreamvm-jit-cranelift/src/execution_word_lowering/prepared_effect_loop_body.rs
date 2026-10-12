//! Source-ordered scalar CLIF body for a prepared BIF loop.
//!
//! The body keeps only the Small counter in machine SSA. Canonical terms and
//! the physical X/Y banks stay with the original Dispatcher. Observable
//! boundaries use the one product callout, qualified by the current source
//! ordinal and source phase in the native frame.

use std::collections::BTreeMap;
use std::mem::offset_of;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, Signature, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use dreamvm_ir::{
    DreamModule, FrameState, Instruction, Operand, Register,
};
use dreamvm_native_statepoint::{
    PreparedEffectLoopGuard, PreparedEffectLoopOperation, PreparedEffectLoopPlan,
    PreparedEffectLoopTarget, PreparedEffectLoopValue,
};
use dreamvm_term::fixnum::{FIXNUM_MIN};

use super::{
    PreparedEffectLoopCodePrefix, PreparedEffectLoopDraft, PreparedEffectLoopFramePrefix,
    PreparedEffectLoopRuntimePrefix,
};

/// Callout kinds carried in `PreparedEffectLoopFramePrefix::callout_kind`.
/// These values are private to ABI 2.1 and are consumed by the typed
/// interpreter bridge, never by a generic source-operation dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum PreparedEffectLoopCalloutKind {
    /// Perform the planned canonical CallExt and its prepared BIF effect.
    Effect = 1,
    /// Re-enter the already-paid Allocate source after an exact miss.
    AllocateMiss = 2,
    /// Check and commit the exact same-function tail transfer.
    TailTransfer = 3,
    /// Retire before an instruction, observer, epoch, or arithmetic boundary.
    BeforeInstruction = 4,
    /// Publish the original budget/pressure yield at this source.
    BudgetYield = 5,
}

/// Private return convention for the body-to-owner callback edge.
///
/// Zero is an internal continue result only for effect completion, a
/// successful Allocate miss callback, or an accepted tail transfer. Every
/// retirement path returns the original typed outcome through a nonzero
/// status and the invocation's owner-side custody.
pub(crate) const PREPARED_EFFECT_LOOP_CONTINUE: u32 = 0;

const CALLBACK_FAILURE: u32 = 1;
const SLOT_STEP_CAP: u32 = 500_000;

// The source plan is private and the caller verifies ABI headers before the
// body call. The code prefix is extended with these two immutable snapshots
// when the provider is wired. Keeping the offsets local makes this draft
// independent from the provider's current layout checkpoint.
const CODE_EXPECTED_EPOCH_OFFSET: i32 = 24;
const CODE_EXPECTED_TRACE_GENERATION_OFFSET: i32 = 32;

#[derive(Debug, Clone, Copy)]
struct BodyVars {
    counter: Variable,
    fcalls: Variable,
    steps: Variable,
}

/// Actual source-derived body CFG and the context that owns its CLIF values.
pub(crate) struct PreparedEffectLoopBodyDraft {
    pub(crate) context: Context,
    pub(crate) source_blocks: Vec<Block>,
    pub(crate) callout_calls: Vec<(u32, PreparedEffectLoopCalloutKind, cranelift_codegen::ir::Inst)>,
}

/// Lower the exact bound plan into scalar CLIF blocks.
///
/// Every branch follows the sealed source target. The source instruction is
/// resolved again through its bound execution IR; the plan's operation class
/// alone is never used to synthesize an instruction.
pub(crate) fn lower_prepared_effect_loop_body(
    module: &DreamModule,
    draft: &PreparedEffectLoopDraft,
) -> Result<PreparedEffectLoopBodyDraft, PreparedEffectLoopBodyError> {
    let plan = draft.plan();
    let binding = plan
        .execution()
        .bind(module)
        .map_err(|_| PreparedEffectLoopBodyError::Binding)?;
    if plan.sites().is_empty()
        || plan.sites().iter().enumerate().any(|(ordinal, site)| {
            usize::try_from(site.ordinal).ok() != Some(ordinal)
        })
    {
        return Err(PreparedEffectLoopBodyError::Binding);
    }

    let mut resolved = Vec::new();
    resolved
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| PreparedEffectLoopBodyError::Storage)?;
    for site in plan.sites() {
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(PreparedEffectLoopBodyError::Binding)?;
        if !matches_source(site.operation, instruction) {
            return Err(PreparedEffectLoopBodyError::Binding);
        }
        resolved.push(instruction);
    }

    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context.func.signature.params.extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry);
    let runtime = params[0];
    let code = params[1];
    let frame = params[2];

    let source_blocks: Vec<_> = (0..plan.sites().len())
        .map(|_| builder.create_block())
        .collect();
    let by_ordinal: BTreeMap<u32, Block> = plan
        .sites()
        .iter()
        .zip(&source_blocks)
        .map(|(site, &block)| (site.ordinal, block))
        .collect();

    let vars = BodyVars {
        counter: builder.declare_var(I64),
        fcalls: builder.declare_var(I32),
        steps: builder.declare_var(I32),
    };
    let counter = load_frame_i64(&mut builder, frame, offset_of!(PreparedEffectLoopFramePrefix, counter));
    let fcalls = load_frame_i32(&mut builder, frame, offset_of!(PreparedEffectLoopFramePrefix, fcalls));
    let steps = load_frame_i32(&mut builder, frame, offset_of!(PreparedEffectLoopFramePrefix, slot_steps));
    builder.def_var(vars.counter, counter);
    builder.def_var(vars.fcalls, fcalls);
    builder.def_var(vars.steps, steps);

    let entry_ordinal = builder.ins().load(
        I32,
        MemFlagsData::trusted(),
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, source_ordinal) as i32,
    );
    let expected_entry = builder.ins().iconst(I32, i64::from(plan.entry()));
    let entry_matches = builder.ins().icmp(IntCC::Equal, entry_ordinal, expected_entry);
    let entry_ok = builder.create_block();
    let refused = builder.create_block();
    builder.ins().brif(entry_matches, entry_ok, &[], refused, &[]);
    builder.switch_to_block(refused);
    let refused_status = builder.ins().iconst(I32, i64::from(CALLBACK_FAILURE));
    builder.ins().return_(&[refused_status]);
    builder.switch_to_block(entry_ok);
    builder.ins().jump(
        *by_ordinal
            .get(&plan.entry())
            .ok_or(PreparedEffectLoopBodyError::Binding)?,
        &[],
    );

    let callout_signature = {
        let mut signature = Signature::new(CallConv::SystemV);
        signature.params.push(AbiParam::new(I64));
        signature.returns.push(AbiParam::new(I32));
        builder.func.import_signature(signature)
    };
    let mut callout_calls = Vec::new();
    callout_calls
        .try_reserve(plan.sites().len())
        .map_err(|_| PreparedEffectLoopBodyError::Storage)?;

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
        let spent = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, fcalls_now, 0);
        let step_limit = builder
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThanOrEqual, steps_now, i64::from(SLOT_STEP_CAP));
        let pressure_set = builder.ins().icmp_imm(IntCC::NotEqual, pressure, 0);
        let spent_or_capped = builder.ins().bor(spent, step_limit);
        let must_yield = builder.ins().bor(spent_or_capped, pressure_set);
        builder.ins().brif(must_yield, budget_block, &[], operation_block, &[]);

        builder.switch_to_block(budget_block);
        emit_callout_context(
            &mut builder,
            frame,
            site.ordinal,
            StandardCost::cost(instruction),
            encode_frame(site.pre_frame),
            current_gc_live(site, instruction),
            PreparedEffectLoopCalloutKind::BudgetYield,
        );
        let budget_status = emit_callout(&mut builder, runtime, frame, callout_signature);
        callout_calls.push((site.ordinal, PreparedEffectLoopCalloutKind::BudgetYield, budget_status));
        let nonzero = builder.ins().icmp_imm(IntCC::NotEqual, budget_status, 0);
        let budget_return = builder.create_block();
        let protocol_failure = builder.create_block();
        builder
            .ins()
            .brif(nonzero, budget_return, &[], protocol_failure, &[]);
        builder.switch_to_block(budget_return);
        builder.ins().return_(&[budget_status]);
        builder.switch_to_block(protocol_failure);
        let protocol_status = builder.ins().iconst(I32, i64::from(CALLBACK_FAILURE));
        builder.ins().return_(&[protocol_status]);

        builder.switch_to_block(operation_block);
        emit_generation_guard(
            &mut builder,
            runtime,
            code,
            frame,
            site.ordinal,
            StandardCost::cost(instruction),
            site.pre_frame,
            current_gc_live(site, instruction),
            callout_signature,
            &mut callout_calls,
        );

        match instruction {
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. } => {
                jump_to_target(&mut builder, site.success, &by_ordinal, refused)?;
            }
            Instruction::Move { .. } => {
                // Register effects are virtual between source boundaries. The
                // source-sealed role recipe materializes them through the
                // original owner before any effect, poll retirement, or exit.
                jump_to_target(&mut builder, site.success, &by_ordinal, refused)?;
            }
            Instruction::Jump { .. } => {
                jump_to_target(&mut builder, site.success, &by_ordinal, refused)?;
            }
            Instruction::Allocate { stack_need, live } => {
                emit_allocate(
                    &mut builder,
                    runtime,
                    code,
                    frame,
                    vars,
                    site.ordinal,
                    *stack_need,
                    *live,
                    site.success,
                    &by_ordinal,
                    callout_signature,
                    &mut callout_calls,
                    refused,
                )?;
            }
            Instruction::CallExt { .. } => {
                emit_callout_context(
                    &mut builder,
                    frame,
                    site.ordinal,
                    StandardCost::cost(instruction),
                    encode_frame(site.pre_frame),
                    current_gc_live(site, instruction),
                    PreparedEffectLoopCalloutKind::Effect,
                );
                let status = emit_callout(&mut builder, runtime, frame, callout_signature);
                callout_calls.push((site.ordinal, PreparedEffectLoopCalloutKind::Effect, status));
                emit_internal_continue(
                    &mut builder,
                    status,
                    site.success,
                    &by_ordinal,
                    refused,
                    frame,
                    vars,
                )?;
            }
            Instruction::GcBif2 { a, b, dst, .. } => {
                emit_small_decrement(
                    &mut builder,
                    frame,
                    vars,
                    plan,
                    site.ordinal,
                    site.pre_frame,
                    current_gc_live(site, instruction),
                    a,
                    b,
                    *dst,
                    site.success,
                    &by_ordinal,
                    runtime,
                    callout_signature,
                    &mut callout_calls,
                    refused,
                )?;
            }
            Instruction::Deallocate { .. } => {
                let no_frame = builder.ins().iconst(I32, 0);
                builder.ins().store(
                    MemFlagsData::trusted(),
                    no_frame,
                    frame,
                    offset_of!(PreparedEffectLoopFramePrefix, logical_frame) as i32,
                );
                jump_to_target(&mut builder, site.success, &by_ordinal, refused)?;
            }
            Instruction::CallOnly { .. } => {
                emit_callout_context(
                    &mut builder,
                    frame,
                    site.ordinal,
                    StandardCost::cost(instruction),
                    encode_frame(site.pre_frame),
                    current_gc_live(site, instruction),
                    PreparedEffectLoopCalloutKind::TailTransfer,
                );
                let status = emit_callout(&mut builder, runtime, frame, callout_signature);
                callout_calls.push((site.ordinal, PreparedEffectLoopCalloutKind::TailTransfer, status));
                emit_internal_continue(
                    &mut builder,
                    status,
                    site.success,
                    &by_ordinal,
                    refused,
                    frame,
                    vars,
                )?;
            }
            Instruction::Return => {
                emit_callout_context(
                    &mut builder,
                    frame,
                    site.ordinal,
                    StandardCost::cost(instruction),
                    encode_frame(site.pre_frame),
                    current_gc_live(site, instruction),
                    PreparedEffectLoopCalloutKind::BeforeInstruction,
                );
                let status = emit_callout(&mut builder, runtime, frame, callout_signature);
                callout_calls.push((site.ordinal, PreparedEffectLoopCalloutKind::BeforeInstruction, status));
                let nonzero = builder.ins().icmp_imm(IntCC::NotEqual, status, 0);
                let return_status = builder.create_block();
                let protocol_failure = builder.create_block();
                builder.ins().brif(nonzero, return_status, &[], protocol_failure, &[]);
                builder.switch_to_block(return_status);
                builder.ins().return_(&[status]);
                builder.switch_to_block(protocol_failure);
                let status = builder.ins().iconst(I32, i64::from(CALLBACK_FAILURE));
                builder.ins().return_(&[status]);
            }
            Instruction::IsInteger { src, .. } => {
                let value = scalar_for_operand(plan, site.ordinal, src, &mut builder, vars)?;
                let integer = match value {
                    ScalarValue::Small(_) => builder.ins().iconst(I32, 1),
                    ScalarValue::Counter(_) => builder.ins().iconst(I32, 1),
                };
                let succeeds = builder.ins().icmp_imm(IntCC::NotEqual, integer, 0);
                branch_guard(
                    &mut builder,
                    succeeds,
                    site.success,
                    site.failure,
                    &by_ordinal,
                    refused,
                    frame,
                    runtime,
                    site.ordinal,
                    site.pre_frame,
                    current_gc_live(site, instruction),
                    callout_signature,
                    &mut callout_calls,
                )?;
            }
            Instruction::IsEqExact { a, b, .. }
            | Instruction::IsGe { a, b, .. }
            | Instruction::IsLt { a, b, .. } => {
                let left = scalar_for_operand(plan, site.ordinal, a, &mut builder, vars)?;
                let right = scalar_for_operand(plan, site.ordinal, b, &mut builder, vars)?;
                let (left, right) = (left.value(&mut builder), right.value(&mut builder));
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
                    refused,
                    frame,
                    runtime,
                    site.ordinal,
                    site.pre_frame,
                    current_gc_live(site, instruction),
                    callout_signature,
                    &mut callout_calls,
                )?;
            }
            _ => return Err(PreparedEffectLoopBodyError::Unsupported),
        }
    }

    builder.switch_to_block(refused);
    let refused_status = builder.ins().iconst(I32, i64::from(CALLBACK_FAILURE));
    builder.ins().return_(&[refused_status]);
    builder.seal_all_blocks();
    builder.finalize();

    Ok(PreparedEffectLoopBodyDraft {
        context,
        source_blocks,
        callout_calls,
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
            Self::Small(value) => builder.ins().iconst(I64, value),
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
    Ok(match role {
        PreparedEffectLoopValue::Small(value) => ScalarValue::Small(value),
        PreparedEffectLoopValue::Argument(argument)
            if argument == plan.shape().count_argument =>
        {
            ScalarValue::Counter(builder.use_var(vars.counter))
        }
        PreparedEffectLoopValue::CounterMinusOne(argument)
            if argument == plan.shape().count_argument =>
        {
            ScalarValue::Counter(builder.use_var(vars.counter))
        }
        _ => return Err(PreparedEffectLoopBodyError::Unsupported),
    })
}

fn emit_source_charge(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    vars: BodyVars,
    site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    instruction: &Instruction,
) -> Result<(), PreparedEffectLoopBodyError> {
    let cost = dreamvm_interp::StandardCost::cost(instruction);
    let fcalls = builder.use_var(vars.fcalls);
    let steps = builder.use_var(vars.steps);
    let fcalls = if cost == 0 {
        fcalls
    } else {
        builder.ins().ssub_sat(fcalls, i32_const(builder, cost as i64))
    };
    let steps = if cost == 0 {
        steps
    } else {
        builder.ins().uadd_sat(steps, i32_const(builder, cost as i64))
    };
    builder.def_var(vars.fcalls, fcalls);
    builder.def_var(vars.steps, steps);
    builder.ins().store(
        MemFlagsData::trusted(),
        fcalls,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, fcalls) as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        steps,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, slot_steps) as i32,
    );
    let source = builder.ins().iconst(I32, i64::from(site.ordinal));
    builder.ins().store(
        MemFlagsData::trusted(),
        source,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, source_ordinal) as i32,
    );
    let debit = i32_const(builder, cost as i64);
    builder.ins().store(
        MemFlagsData::trusted(),
        debit,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, paid_debit) as i32,
    );
    Ok(())
}

fn emit_generation_guard(
    builder: &mut FunctionBuilder<'_>,
    runtime: Value,
    code: Value,
    frame: Value,
    ordinal: u32,
    debit: u32,
    frame_state: FrameState,
    gc_live: Option<u16>,
    callout_signature: cranelift_codegen::ir::SigRef,
    calls: &mut Vec<(u32, PreparedEffectLoopCalloutKind, cranelift_codegen::ir::Inst)>,
) {
    let runtime_code_epoch = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, code_epoch) as i32,
    );
    let runtime_trace_generation = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, trace_generation) as i32,
    );
    let current_code_epoch = builder
        .ins()
        .atomic_load(I64, MemFlagsData::trusted(), runtime_code_epoch);
    let current_trace_generation = builder
        .ins()
        .atomic_load(I64, MemFlagsData::trusted(), runtime_trace_generation);
    let expected_code_epoch = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        code,
        CODE_EXPECTED_EPOCH_OFFSET,
    );
    let expected_trace_generation = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        code,
        CODE_EXPECTED_TRACE_GENERATION_OFFSET,
    );
    let code_changed = builder
        .ins()
        .icmp(IntCC::NotEqual, current_code_epoch, expected_code_epoch);
    let trace_changed = builder.ins().icmp(
        IntCC::NotEqual,
        current_trace_generation,
        expected_trace_generation,
    );
    let changed = builder.ins().bor(code_changed, trace_changed);
    let retire = builder.create_block();
    let continue_block = builder.create_block();
    builder.ins().brif(changed, retire, &[], continue_block, &[]);
    builder.switch_to_block(retire);
    emit_callout_context(
        builder,
        frame,
        ordinal,
        debit,
        encode_frame(frame_state),
        gc_live,
        PreparedEffectLoopCalloutKind::BeforeInstruction,
    );
    let status = emit_callout(builder, runtime, frame, callout_signature);
    calls.push((ordinal, PreparedEffectLoopCalloutKind::BeforeInstruction, status));
    builder.ins().return_(&[status]);
    builder.switch_to_block(continue_block);
}

fn emit_allocate(
    builder: &mut FunctionBuilder<'_>,
    runtime: Value,
    _code: Value,
    frame: Value,
    _vars: BodyVars,
    ordinal: u32,
    slots: u16,
    live: u16,
    success: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    callout_signature: cranelift_codegen::ir::SigRef,
    calls: &mut Vec<(u32, PreparedEffectLoopCalloutKind, cranelift_codegen::ir::Inst)>,
    refused: Block,
) -> Result<(), PreparedEffectLoopBodyError> {
    let live_value = i32_const(builder, i64::from(live));
    builder.ins().store(
        MemFlagsData::trusted(),
        live_value,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, gc_live) as i32,
    );
    let frame_value = i32_const(builder, i64::from(slots));
    builder.ins().store(
        MemFlagsData::trusted(),
        frame_value,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, logical_frame) as i32,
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

    // Match request_young_capacity(slots + 1): its shared exact predicate
    // adds baseline stack, requested stack words, and one reserved word in
    // this order with saturating arithmetic.
    let requested = builder
        .ins()
        .uadd_sat(base_stack, i64_const(builder, i64::from(slots) + 1));
    let with_reserved = builder.ins().uadd_sat(requested, i64_const(builder, 1));
    let total = builder.ins().uadd_sat(occupied, with_reserved);
    let unlimited = builder.ins().icmp_imm(IntCC::Equal, cap, 0);
    let within_capacity = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, total, cap);
    let fits = builder.ins().bor(unlimited, within_capacity);
    let miss = builder.create_block();
    let success_block = builder.create_block();
    builder.ins().brif(fits, success_block, &[], miss, &[]);

    builder.switch_to_block(miss);
    emit_callout_context(
        builder,
        frame,
        ordinal,
        0,
        encode_frame(FrameState::NoFrame),
        Some(live),
        PreparedEffectLoopCalloutKind::AllocateMiss,
    );
    let status = emit_callout(builder, runtime, frame, callout_signature);
    calls.push((ordinal, PreparedEffectLoopCalloutKind::AllocateMiss, status));
    emit_internal_continue(
        builder,
        status,
        success,
        blocks,
        refused,
        frame,
        BodyVars {
            counter: builder.declare_var(I64),
            fcalls: builder.declare_var(I32),
            steps: builder.declare_var(I32),
        },
    )?;

    builder.switch_to_block(success_block);
    jump_to_target(builder, success, blocks, refused)
}

fn emit_small_decrement(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    vars: BodyVars,
    plan: &PreparedEffectLoopPlan,
    ordinal: u32,
    frame_state: FrameState,
    gc_live: Option<u16>,
    left: &Operand,
    right: &Operand,
    destination: Register,
    success: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    runtime: Value,
    callout_signature: cranelift_codegen::ir::SigRef,
    calls: &mut Vec<(u32, PreparedEffectLoopCalloutKind, cranelift_codegen::ir::Inst)>,
    refused: Block,
) -> Result<(), PreparedEffectLoopBodyError> {
    if !matches!(destination, Register::X(_))
        || !matches!(scalar_for_operand(plan, ordinal, left, builder, vars)?, ScalarValue::Counter(_))
        || !matches!(scalar_for_operand(plan, ordinal, right, builder, vars)?, ScalarValue::Small(1))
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
    emit_callout_context(
        builder,
        frame,
        ordinal,
        0,
        encode_frame(frame_state),
        gc_live,
        PreparedEffectLoopCalloutKind::BeforeInstruction,
    );
    let status = emit_callout(builder, runtime, frame, callout_signature);
    calls.push((ordinal, PreparedEffectLoopCalloutKind::BeforeInstruction, status));
    builder.ins().return_(&[status]);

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
    jump_to_target(builder, success, blocks, refused)
}

fn branch_guard(
    builder: &mut FunctionBuilder<'_>,
    succeeds: Value,
    success: Option<PreparedEffectLoopTarget>,
    failure: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    refused: Block,
    frame: Value,
    runtime: Value,
    ordinal: u32,
    frame_state: FrameState,
    gc_live: Option<u16>,
    callout_signature: cranelift_codegen::ir::SigRef,
    calls: &mut Vec<(u32, PreparedEffectLoopCalloutKind, cranelift_codegen::ir::Inst)>,
) -> Result<(), PreparedEffectLoopBodyError> {
    let success_block = target_block(success, blocks, refused)?;
    let failure_block = match failure {
        Some(PreparedEffectLoopTarget::Site(target)) => *blocks
            .get(&target)
            .ok_or(PreparedEffectLoopBodyError::Binding)?,
        Some(PreparedEffectLoopTarget::OriginalExit) | None => {
            let block = builder.create_block();
            builder.switch_to_block(block);
            emit_callout_context(
                builder,
                frame,
                ordinal,
                0,
                encode_frame(frame_state),
                gc_live,
                PreparedEffectLoopCalloutKind::BeforeInstruction,
            );
            let status = emit_callout(builder, runtime, frame, callout_signature);
            calls.push((ordinal, PreparedEffectLoopCalloutKind::BeforeInstruction, status));
            builder.ins().return_(&[status]);
            block
        }
    };
    builder.ins().brif(succeeds, success_block, &[], failure_block, &[]);
    Ok(())
}

fn emit_internal_continue(
    builder: &mut FunctionBuilder<'_>,
    status: Value,
    successor: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    refused: Block,
    frame: Value,
    vars: BodyVars,
) -> Result<(), PreparedEffectLoopBodyError> {
    let continue_block = builder.create_block();
    let stop_block = builder.create_block();
    let is_continue = builder
        .ins()
        .icmp_imm(IntCC::Equal, status, i64::from(PREPARED_EFFECT_LOOP_CONTINUE));
    builder
        .ins()
        .brif(is_continue, continue_block, &[], stop_block, &[]);
    builder.switch_to_block(stop_block);
    builder.ins().return_(&[status]);
    builder.switch_to_block(continue_block);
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
    jump_to_target(builder, successor, blocks, refused)
}

fn emit_callout_context(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    ordinal: u32,
    debit: u32,
    logical_frame: u32,
    gc_live: Option<u16>,
    kind: PreparedEffectLoopCalloutKind,
) {
    for (offset, value) in [
        (
            offset_of!(PreparedEffectLoopFramePrefix, source_ordinal) as i32,
            i32_const(builder, i64::from(ordinal)),
        ),
        (
            offset_of!(PreparedEffectLoopFramePrefix, paid_debit) as i32,
            i32_const(builder, i64::from(debit)),
        ),
        (
            offset_of!(PreparedEffectLoopFramePrefix, logical_frame) as i32,
            i32_const(builder, i64::from(logical_frame)),
        ),
        (
            offset_of!(PreparedEffectLoopFramePrefix, callout_kind) as i32,
            i32_const(builder, i64::from(kind as u32)),
        ),
    ] {
        builder
            .ins()
            .store(MemFlagsData::trusted(), value, frame, offset);
    }
    let live_present = builder.ins().iconst(I32, i64::from(gc_live.is_some()));
    let live = i32_const(builder, i64::from(gc_live.unwrap_or_default()));
    builder.ins().store(
        MemFlagsData::trusted(),
        live_present,
        frame,
        (offset_of!(PreparedEffectLoopFramePrefix, gc_live) + 4) as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        live,
        frame,
        offset_of!(PreparedEffectLoopFramePrefix, gc_live) as i32,
    );
}

fn emit_callout(
    builder: &mut FunctionBuilder<'_>,
    runtime: Value,
    frame: Value,
    signature: cranelift_codegen::ir::SigRef,
) -> cranelift_codegen::ir::Inst {
    let address = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset_of!(PreparedEffectLoopRuntimePrefix, callout) as i32,
    );
    builder.ins().call_indirect(signature, address, &[frame])
}

fn jump_to_target(
    builder: &mut FunctionBuilder<'_>,
    target: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    refused: Block,
) -> Result<(), PreparedEffectLoopBodyError> {
    let target = target_block(target, blocks, refused)?;
    builder.ins().jump(target, &[]);
    Ok(())
}

fn target_block(
    target: Option<PreparedEffectLoopTarget>,
    blocks: &BTreeMap<u32, Block>,
    refused: Block,
) -> Result<Block, PreparedEffectLoopBodyError> {
    match target {
        Some(PreparedEffectLoopTarget::Site(ordinal)) => blocks
            .get(&ordinal)
            .copied()
            .ok_or(PreparedEffectLoopBodyError::Binding),
        Some(PreparedEffectLoopTarget::OriginalExit) | None => Ok(refused),
    }
}

fn current_gc_live(
    site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    instruction: &Instruction,
) -> Option<u16> {
    if let Instruction::Allocate { live, .. } = instruction {
        Some(*live)
    } else if site.pre_frame == FrameState::NoFrame {
        None
    } else {
        None
    }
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

fn matches_source(operation: PreparedEffectLoopOperation, instruction: &Instruction) -> bool {
    use Instruction as I;
    use PreparedEffectLoopOperation as O;
    matches!(
        (operation, instruction),
        (O::Marker, I::FuncInfo { .. } | I::Label { .. } | I::Line { .. } | I::DebugLine { .. })
            | (O::Move, I::Move { .. })
            | (O::Guard(PreparedEffectLoopGuard::IsEqExact), I::IsEqExact { .. })
            | (O::Guard(PreparedEffectLoopGuard::IsInteger), I::IsInteger { .. })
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

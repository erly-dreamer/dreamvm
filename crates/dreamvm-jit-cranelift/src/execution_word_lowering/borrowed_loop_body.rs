//! Complete source-derived loop body for the borrowed-native-loop product.
//!
//! Pure source operations are emitted as local CLIF. The only recurring
//! boundary is the original canonical CallExt; exits publish one exact source
//! receipt through the original owner.

use core::mem::size_of;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I16, I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, Inst, InstBuilder, MemFlagsData, Signature, Value,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::{NATIVE_SLOT_STEP_CAP, NativeBorrowedLoopExit};
use dreamvm_ir::{DreamModule, FrameState, FunctionIr, ModuleValue, Register};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::{
    BorrowedLoopGuard, BorrowedLoopOperand, BorrowedLoopOperation, BorrowedLoopPlan,
    BorrowedLoopSite, BorrowedLoopTarget, BorrowedLoopValue,
};

use super::borrowed_loop::{
    BorrowedLoopLoweringError, prepare_borrowed_loop_sources, verify_borrowed_loop_sources,
};
use super::borrowed_loop_entry_adapter::{
    BorrowedLoopPrefixGeometry, borrowed_loop_prefix_geometry,
};

const STATUS_CONTINUE: i64 = 0;
const STATUS_PROTOCOL_FAILURE: i64 = 3;
const STATUS_REFUSED: i64 = 7;

const CALLBACK_CALL_EXT: i64 = 0;
const CALLBACK_BOUNDARY: i64 = 1;

/// Retained source proof and the actual emitted body function.
pub(crate) struct BorrowedLoopBodyDraft {
    pub(crate) plan: BorrowedLoopPlan,
    pub(crate) context: Context,
    pub(crate) source_calls: Vec<BorrowedLoopSourceCall>,
}

/// One source-bound direct call to the unique local boundary thunk.
pub(crate) struct BorrowedLoopSourceCall {
    pub(crate) ordinal: u32,
    pub(crate) call: Inst,
    pub(crate) callback_kind: u32,
    pub(crate) detail: u32,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum BorrowedLoopEmitError {
    #[error(transparent)]
    Source(#[from] BorrowedLoopLoweringError),
    #[error("borrowed-loop source cannot be represented by this closed emitter")]
    Unsupported,
    #[error("borrowed-loop emission storage reservation failed")]
    Storage,
    #[error(transparent)]
    Module(#[from] ModuleError),
}

struct BodyVariables {
    counter: Variable,
    counter_minus_one: Variable,
    fcalls: Variable,
    steps: Variable,
    gc_live_present: Variable,
    gc_live: Variable,
}

/// Emit the entry, closed body and local canonical callback thunk.
#[allow(
    clippy::result_large_err,
    reason = "keep the original source refusal and module error typed"
)]
pub(crate) fn emit_borrowed_loop_definitions(
    object: &mut ObjectModule,
    module: &DreamModule,
    function: &FunctionIr,
    bifs: &BifTable,
    entry_name: &str,
    body_name: &str,
    boundary_name: &str,
) -> Result<BorrowedLoopPlan, BorrowedLoopEmitError> {
    let plan = prepare_borrowed_loop_sources(module, function, bifs)?;
    emit_prepared_borrowed_loop_definitions(
        object,
        module,
        function,
        bifs,
        plan,
        entry_name,
        body_name,
        boundary_name,
    )
}

/// Emit definitions from the plan already admitted by the provider.
#[allow(
    clippy::result_large_err,
    reason = "keep the original source refusal and module error typed"
)]
pub(crate) fn emit_prepared_borrowed_loop_definitions(
    object: &mut ObjectModule,
    module: &DreamModule,
    function: &FunctionIr,
    bifs: &BifTable,
    plan: BorrowedLoopPlan,
    entry_name: &str,
    body_name: &str,
    boundary_name: &str,
) -> Result<BorrowedLoopPlan, BorrowedLoopEmitError> {
    verify_borrowed_loop_sources(module, function, &plan, bifs)?;
    emit_bound_borrowed_loop_definitions(object, plan, entry_name, body_name, boundary_name)
}

#[allow(
    clippy::result_large_err,
    reason = "keep the original source refusal and module error typed"
)]
pub(crate) fn emit_bound_borrowed_loop_definitions(
    object: &mut ObjectModule,
    plan: BorrowedLoopPlan,
    entry_name: &str,
    body_name: &str,
    boundary_name: &str,
) -> Result<BorrowedLoopPlan, BorrowedLoopEmitError> {
    let mut thunk_context = object.make_context();
    thunk_context.func.signature = boundary_signature();
    let thunk_id =
        object.declare_function(boundary_name, Linkage::Local, &thunk_context.func.signature)?;
    let thunk_ref;
    let mut body_context = object.make_context();
    body_context.func.signature = body_signature();
    let body_id =
        object.declare_function(body_name, Linkage::Local, &body_context.func.signature)?;
    thunk_ref = object.declare_func_in_func(thunk_id, &mut body_context.func);
    let mut body = lower_borrowed_loop_body(plan, body_context, thunk_ref)?;

    let mut thunk_helper_context = object.make_context();
    thunk_helper_context.func.signature = boundary_signature();
    let mut thunk = lower_boundary_thunk(thunk_helper_context)?;
    let mut entry_context = object.make_context();
    entry_context.func.signature = entry_signature();
    let entry_id =
        object.declare_function(entry_name, Linkage::Export, &entry_context.func.signature)?;
    let body_ref = object.declare_func_in_func(body_id, &mut entry_context.func);
    let mut entry = lower_borrowed_loop_entry(entry_context, body_ref)?;

    // Definitions use the same source-bound plan through object emission.
    object.define_function(thunk_id, &mut thunk.context)?;
    object.define_function(body_id, &mut body.context)?;
    object.define_function(entry_id, &mut entry.context)?;
    Ok(body.plan)
}

fn body_signature() -> Signature {
    let mut signature = Signature::new(CallConv::SystemV);
    signature.params.extend([AbiParam::new(I64); 3]);
    signature.returns.push(AbiParam::new(I32));
    signature
}

fn entry_signature() -> Signature {
    body_signature()
}

fn boundary_signature() -> Signature {
    let mut signature = Signature::new(CallConv::SystemV);
    signature.params.extend([AbiParam::new(I64); 3]);
    signature.params.extend([AbiParam::new(I32); 3]);
    signature.returns.push(AbiParam::new(I32));
    signature
}

fn lower_borrowed_loop_body(
    plan: BorrowedLoopPlan,
    mut context: Context,
    boundary: FuncRef,
) -> Result<BorrowedLoopBodyDraft, BorrowedLoopEmitError> {
    let geometry = borrowed_loop_prefix_geometry();
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let invalid = builder.create_block();
    let source_blocks: Vec<Block> = plan
        .sites()
        .iter()
        .map(|_| builder.create_block())
        .collect();
    let mut source_calls = Vec::new();
    source_calls
        .try_reserve_exact(plan.sites().len().saturating_add(8))
        .map_err(|_| BorrowedLoopEmitError::Storage)?;

    let variables = BodyVariables {
        counter: builder.declare_var(I64),
        counter_minus_one: builder.declare_var(I64),
        fcalls: builder.declare_var(I32),
        steps: builder.declare_var(I32),
        gc_live_present: builder.declare_var(I32),
        gc_live: builder.declare_var(I32),
    };
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let parameters = builder.block_params(entry).to_vec();
    let runtime = parameters[0];
    let code = parameters[1];
    let frame = parameters[2];
    let initial_gc_live_present = builder.ins().load(
        I32,
        MemFlagsData::new(),
        frame,
        geometry.gc_live_present as i32,
    );
    builder.def_var(variables.gc_live_present, initial_gc_live_present);
    let initial_gc_live =
        builder
            .ins()
            .load(I32, MemFlagsData::new(), frame, geometry.gc_live as i32);
    builder.def_var(variables.gc_live, initial_gc_live);
    let count_argument = usize::from(plan.shape().count_argument);
    let count_bit = 1i64 << count_argument;
    let small_mask =
        builder
            .ins()
            .load(I32, MemFlagsData::new(), frame, geometry.small_mask as i32);
    let count_bit = builder.ins().iconst(I32, count_bit);
    let count_present = builder.ins().band(small_mask, count_bit);
    let count_present = builder.ins().icmp_imm(IntCC::NotEqual, count_present, 0);
    let count_small = builder.create_block();
    let count_deopt = builder.create_block();
    builder
        .ins()
        .brif(count_present, count_small, &[], count_deopt, &[]);

    builder.switch_to_block(count_small);
    let counter = builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        (geometry.small_values + count_argument * size_of::<i64>()) as i32,
    );
    builder.def_var(variables.counter, counter);
    builder.def_var(variables.counter_minus_one, counter);
    let fcalls = builder
        .ins()
        .load(I32, MemFlagsData::new(), frame, geometry.fcalls as i32);
    builder.def_var(variables.fcalls, fcalls);
    let steps = builder.ins().load(
        I32,
        MemFlagsData::new(),
        frame,
        geometry.slot_steps_before as i32,
    );
    builder.def_var(variables.steps, steps);
    builder
        .ins()
        .jump(source_blocks[plan.entry() as usize], &[]);

    builder.switch_to_block(count_deopt);
    emit_boundary_receipt(
        &mut builder,
        BoundarySource {
            runtime,
            code,
            frame,
            boundary,
            geometry: &geometry,
            site: plan
                .sites()
                .get(plan.entry() as usize)
                .ok_or(BorrowedLoopEmitError::Unsupported)?,
            ordinal: plan.entry(),
            before_steps: None,
            after_steps: None,
            fcalls: None,
            counter: None,
            next_counter: None,
            gc_live_present: Some(initial_gc_live_present),
            gc_live: Some(initial_gc_live),
            paid: false,
            mode: NativeBorrowedLoopExit::Deopt as u32,
            callback_kind: CALLBACK_BOUNDARY as u32,
            source_calls: &mut source_calls,
            return_result: true,
        },
    )?;

    for site in plan.sites().iter().copied() {
        let source = source_blocks
            .get(site.ordinal as usize)
            .copied()
            .ok_or(BorrowedLoopEmitError::Unsupported)?;
        builder.switch_to_block(source);
        let before_steps = builder.use_var(variables.steps);
        let before_fcalls = builder.use_var(variables.fcalls);
        let debit = site.opcode_debit;
        let after_fcalls = emit_saturating_sub_i32(&mut builder, before_fcalls, debit);
        let after_steps = emit_saturating_add_u32(&mut builder, before_steps, site.slot_step_cost);
        builder.def_var(variables.fcalls, after_fcalls);
        builder.def_var(variables.steps, after_steps);

        let pressure = builder.ins().load(
            I32,
            MemFlagsData::new(),
            frame,
            geometry.young_pressure as i32,
        );
        let yield_enabled = builder.ins().load(
            I32,
            MemFlagsData::new(),
            frame,
            geometry.yield_enabled as i32,
        );
        let budget_or_pressure = emit_budget_predicate(
            &mut builder,
            after_fcalls,
            after_steps,
            pressure,
            yield_enabled,
        );
        let operation_ready = builder.create_block();
        let not_budget = builder.ins().icmp_imm(IntCC::Equal, budget_or_pressure, 0);
        emit_boundary_branch(
            &mut builder,
            not_budget,
            operation_ready,
            runtime,
            code,
            frame,
            boundary,
            &geometry,
            &site,
            before_steps,
            after_steps,
            after_fcalls,
            &variables,
            NativeBorrowedLoopExit::Budget as u32,
            true,
            &mut source_calls,
        )?;
        builder.switch_to_block(operation_ready);

        // The canonical Dispatcher charges and runs its budget/pressure poll
        // before its per-source code-epoch check. Retire with that same paid
        // receipt if either generation changed before the source operation.
        let epoch_ok = emit_generation_matches(
            &mut builder,
            runtime,
            code,
            geometry.code_epoch,
            geometry.captured_code_epoch,
        );
        let epoch_ready = builder.create_block();
        emit_boundary_branch(
            &mut builder,
            epoch_ok,
            epoch_ready,
            runtime,
            code,
            frame,
            boundary,
            &geometry,
            &site,
            before_steps,
            after_steps,
            after_fcalls,
            &variables,
            NativeBorrowedLoopExit::Epoch as u32,
            true,
            &mut source_calls,
        )?;
        builder.switch_to_block(epoch_ready);

        let trace_ok = emit_generation_matches(
            &mut builder,
            runtime,
            code,
            geometry.trace_pattern_generation,
            geometry.captured_trace_pattern_generation,
        );
        let trace_ready = builder.create_block();
        emit_boundary_branch(
            &mut builder,
            trace_ok,
            trace_ready,
            runtime,
            code,
            frame,
            boundary,
            &geometry,
            &site,
            before_steps,
            after_steps,
            after_fcalls,
            &variables,
            NativeBorrowedLoopExit::TraceChanged as u32,
            true,
            &mut source_calls,
        )?;
        builder.switch_to_block(trace_ready);

        emit_operation(
            &mut builder,
            &site,
            &source_blocks,
            runtime,
            code,
            frame,
            boundary,
            &geometry,
            &variables,
            invalid,
            before_steps,
            after_steps,
            after_fcalls,
            &mut source_calls,
        )?;
    }

    builder.switch_to_block(invalid);
    let status = builder.ins().iconst(I32, STATUS_PROTOCOL_FAILURE);
    builder.ins().return_(&[status]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(BorrowedLoopBodyDraft {
        plan,
        context,
        source_calls,
    })
}

struct BoundarySource<'a> {
    runtime: Value,
    code: Value,
    frame: Value,
    boundary: FuncRef,
    geometry: &'a BorrowedLoopPrefixGeometry,
    site: &'a BorrowedLoopSite,
    ordinal: u32,
    before_steps: Option<Value>,
    after_steps: Option<Value>,
    fcalls: Option<Value>,
    counter: Option<Value>,
    next_counter: Option<Value>,
    gc_live_present: Option<Value>,
    gc_live: Option<Value>,
    paid: bool,
    mode: u32,
    callback_kind: u32,
    source_calls: &'a mut Vec<BorrowedLoopSourceCall>,
    return_result: bool,
}

fn emit_boundary_branch(
    builder: &mut FunctionBuilder<'_>,
    condition: Value,
    success: Block,
    runtime: Value,
    code: Value,
    frame: Value,
    boundary: FuncRef,
    geometry: &BorrowedLoopPrefixGeometry,
    site: &BorrowedLoopSite,
    before_steps: Value,
    after_steps: Value,
    fcalls: Value,
    variables: &BodyVariables,
    mode: u32,
    paid: bool,
    source_calls: &mut Vec<BorrowedLoopSourceCall>,
) -> Result<(), BorrowedLoopEmitError> {
    let exit = builder.create_block();
    builder.ins().brif(condition, success, &[], exit, &[]);
    builder.switch_to_block(exit);
    let counter = builder.use_var(variables.counter);
    let counter_minus_one = builder.use_var(variables.counter_minus_one);
    let gc_live_present = builder.use_var(variables.gc_live_present);
    let gc_live = builder.use_var(variables.gc_live);
    emit_boundary_receipt(
        builder,
        BoundarySource {
            runtime,
            code,
            frame,
            boundary,
            geometry,
            site,
            ordinal: site.ordinal,
            before_steps: Some(before_steps),
            after_steps: Some(after_steps),
            fcalls: Some(fcalls),
            counter: Some(counter),
            next_counter: Some(counter_minus_one),
            gc_live_present: Some(gc_live_present),
            gc_live: Some(gc_live),
            paid,
            mode,
            callback_kind: CALLBACK_BOUNDARY as u32,
            source_calls,
            return_result: true,
        },
    )
}

fn emit_operation(
    builder: &mut FunctionBuilder<'_>,
    site: &BorrowedLoopSite,
    source_blocks: &[Block],
    runtime: Value,
    code: Value,
    frame: Value,
    boundary: FuncRef,
    geometry: &BorrowedLoopPrefixGeometry,
    variables: &BodyVariables,
    invalid: Block,
    before_steps: Value,
    after_steps: Value,
    after_fcalls: Value,
    source_calls: &mut Vec<BorrowedLoopSourceCall>,
) -> Result<(), BorrowedLoopEmitError> {
    match site.operation {
        BorrowedLoopOperation::Marker | BorrowedLoopOperation::Move { .. } => {
            jump_target(builder, site.success, source_blocks, None)?;
        }
        BorrowedLoopOperation::Guard {
            predicate,
            left: left_operand,
            right,
        } => {
            let left = value_for_operand(builder, &site, left_operand, variables)?;
            let condition = match (predicate, right) {
                (BorrowedLoopGuard::IsInteger, None) => {
                    if !operand_is_proven_small(&site, left_operand) {
                        return Err(BorrowedLoopEmitError::Unsupported);
                    }
                    let true_value = builder.ins().iconst(I32, 1);
                    true_value
                }
                (predicate, Some(right)) => {
                    let right = value_for_operand(builder, &site, right, variables)?;
                    match predicate {
                        BorrowedLoopGuard::ExactEquality => {
                            builder.ins().icmp(IntCC::Equal, left, right)
                        }
                        BorrowedLoopGuard::IsGreaterOrEqual => {
                            builder
                                .ins()
                                .icmp(IntCC::SignedGreaterThanOrEqual, left, right)
                        }
                        BorrowedLoopGuard::IsLessThan => {
                            builder.ins().icmp(IntCC::SignedLessThan, left, right)
                        }
                        BorrowedLoopGuard::IsInteger => {
                            return Err(BorrowedLoopEmitError::Unsupported);
                        }
                    }
                }
                _ => return Err(BorrowedLoopEmitError::Unsupported),
            };
            let success = resolve_target(site.success, source_blocks, None)?;
            if matches!(site.failure, Some(BorrowedLoopTarget::Site(_))) {
                let failure = resolve_target(site.failure, source_blocks, None)?;
                builder.ins().brif(condition, success, &[], failure, &[]);
            } else {
                emit_boundary_branch(
                    builder,
                    condition,
                    success,
                    runtime,
                    code,
                    frame,
                    boundary,
                    geometry,
                    site,
                    before_steps,
                    after_steps,
                    after_fcalls,
                    variables,
                    NativeBorrowedLoopExit::Deopt as u32,
                    true,
                    source_calls,
                )?;
            }
        }
        BorrowedLoopOperation::Allocate { slots, live } => {
            let capacity_ok = emit_capacity_predicate(builder, frame, geometry, slots)?;
            let allocated = builder.create_block();
            let refused = builder.create_block();
            builder
                .ins()
                .brif(capacity_ok, allocated, &[], refused, &[]);
            builder.switch_to_block(refused);
            let counter = builder.use_var(variables.counter);
            let counter_minus_one = builder.use_var(variables.counter_minus_one);
            let gc_live_present = builder.ins().iconst(I32, 1);
            let gc_live = builder.ins().iconst(I32, i64::from(live));
            emit_source_state(
                builder,
                frame,
                geometry,
                site,
                before_steps,
                after_steps,
                after_fcalls,
                Some(counter),
                Some(counter_minus_one),
                Some(gc_live_present),
                Some(gc_live),
                true,
            )?;
            let ordinal = builder.ins().iconst(I32, i64::from(site.ordinal));
            let kind = builder.ins().iconst(I32, CALLBACK_BOUNDARY);
            let detail = builder
                .ins()
                .iconst(I32, NativeBorrowedLoopExit::AllocationRefused as i64);
            let call = builder
                .ins()
                .call(boundary, &[runtime, code, frame, ordinal, kind, detail]);
            source_calls.push(BorrowedLoopSourceCall {
                ordinal: site.ordinal,
                call,
                callback_kind: CALLBACK_BOUNDARY as u32,
                detail: NativeBorrowedLoopExit::AllocationRefused as u32,
            });
            let result = builder.inst_results(call)[0];
            let continue_to_allocation =
                builder
                    .ins()
                    .icmp_imm(IntCC::Equal, result, STATUS_CONTINUE);
            let refused_result = builder.create_block();
            builder
                .ins()
                .brif(continue_to_allocation, allocated, &[], refused_result, &[]);
            builder.switch_to_block(refused_result);
            builder.ins().return_(&[result]);
            builder.switch_to_block(allocated);
            let live_present = builder.ins().iconst(I32, 1);
            let live_value = builder.ins().iconst(I32, i64::from(live));
            builder.def_var(variables.gc_live_present, live_present);
            builder.def_var(variables.gc_live, live_value);
            jump_target(builder, site.success, source_blocks, None)?;
        }
        BorrowedLoopOperation::CallExt { .. } => {
            let counter = builder.use_var(variables.counter);
            let counter_minus_one = builder.use_var(variables.counter_minus_one);
            let gc_live_present = builder.use_var(variables.gc_live_present);
            let gc_live = builder.use_var(variables.gc_live);
            emit_source_state(
                builder,
                frame,
                geometry,
                site,
                before_steps,
                after_steps,
                after_fcalls,
                Some(counter),
                Some(counter_minus_one),
                Some(gc_live_present),
                Some(gc_live),
                true,
            )?;
            let ordinal = builder.ins().iconst(I32, i64::from(site.ordinal));
            let kind = builder.ins().iconst(I32, CALLBACK_CALL_EXT);
            let detail = builder.ins().iconst(I32, 0);
            let call = builder
                .ins()
                .call(boundary, &[runtime, code, frame, ordinal, kind, detail]);
            source_calls.push(BorrowedLoopSourceCall {
                ordinal: site.ordinal,
                call,
                callback_kind: CALLBACK_CALL_EXT as u32,
                detail: 0,
            });
            let status = builder.inst_results(call)[0];
            let continued = builder.create_block();
            let not_continue = builder.create_block();
            let is_continue = builder
                .ins()
                .icmp_imm(IntCC::Equal, status, STATUS_CONTINUE);
            builder
                .ins()
                .brif(is_continue, continued, &[], not_continue, &[]);
            builder.switch_to_block(not_continue);
            builder.ins().return_(&[status]);
            builder.switch_to_block(continued);
            let target = target_ordinal(site.success)?;
            let returned_ordinal = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                geometry.source_ordinal as i32,
            );
            let exact_successor =
                builder
                    .ins()
                    .icmp_imm(IntCC::Equal, returned_ordinal, i64::from(target));
            let successor_ok = builder.create_block();
            builder
                .ins()
                .brif(exact_successor, successor_ok, &[], invalid, &[]);
            builder.switch_to_block(successor_ok);
            let refreshed_fcalls =
                builder
                    .ins()
                    .load(I32, MemFlagsData::new(), frame, geometry.fcalls as i32);
            builder.def_var(variables.fcalls, refreshed_fcalls);
            let refreshed_steps = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                geometry.slot_steps_before as i32,
            );
            builder.def_var(variables.steps, refreshed_steps);
            let refreshed_gc_live_present = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                geometry.gc_live_present as i32,
            );
            builder.def_var(variables.gc_live_present, refreshed_gc_live_present);
            let refreshed_gc_live =
                builder
                    .ins()
                    .load(I32, MemFlagsData::new(), frame, geometry.gc_live as i32);
            builder.def_var(variables.gc_live, refreshed_gc_live);
            let target_block = source_blocks
                .get(target as usize)
                .copied()
                .ok_or(BorrowedLoopEmitError::Unsupported)?;
            builder.ins().jump(target_block, &[]);
        }
        BorrowedLoopOperation::SmallSubtract { .. } => {
            let counter = builder.use_var(variables.counter);
            let above_min = builder.ins().icmp_imm(
                IntCC::SignedGreaterThan,
                counter,
                dreamvm_term::fixnum::FIXNUM_MIN,
            );
            let subtract = builder.create_block();
            let overflow = builder.create_block();
            builder.ins().brif(above_min, subtract, &[], overflow, &[]);
            builder.switch_to_block(overflow);
            let counter_minus_one = builder.use_var(variables.counter_minus_one);
            let gc_live_present = builder.use_var(variables.gc_live_present);
            let gc_live = builder.use_var(variables.gc_live);
            emit_boundary_receipt(
                builder,
                BoundarySource {
                    runtime,
                    code,
                    frame,
                    boundary,
                    geometry,
                    site,
                    ordinal: site.ordinal,
                    before_steps: Some(before_steps),
                    after_steps: Some(after_steps),
                    fcalls: Some(after_fcalls),
                    counter: Some(counter),
                    next_counter: Some(counter_minus_one),
                    gc_live_present: Some(gc_live_present),
                    gc_live: Some(gc_live),
                    paid: true,
                    mode: NativeBorrowedLoopExit::Deopt as u32,
                    callback_kind: CALLBACK_BOUNDARY as u32,
                    source_calls,
                    return_result: true,
                },
            )?;
            builder.switch_to_block(subtract);
            let decremented = builder.ins().iadd_imm(counter, -1);
            builder.def_var(variables.counter_minus_one, decremented);
            let live_present = builder.ins().iconst(I32, 1);
            let live_value = builder.ins().iconst(
                I32,
                i64::from(match site.operation {
                    BorrowedLoopOperation::SmallSubtract { live, .. } => live,
                    _ => 0,
                }),
            );
            builder.def_var(variables.gc_live_present, live_present);
            builder.def_var(variables.gc_live, live_value);
            jump_target(builder, site.success, source_blocks, None)?;
        }
        BorrowedLoopOperation::Deallocate { .. } => {
            jump_target(builder, site.success, source_blocks, None)?;
        }
        BorrowedLoopOperation::CallOnly { .. } => {
            let target = target_ordinal(site.success)?;
            let decremented = builder.use_var(variables.counter_minus_one);
            builder.def_var(variables.counter, decremented);
            let target_block = source_blocks
                .get(target as usize)
                .copied()
                .ok_or(BorrowedLoopEmitError::Unsupported)?;
            builder.ins().jump(target_block, &[]);
        }
        BorrowedLoopOperation::Return => {
            let counter = builder.use_var(variables.counter);
            let counter_minus_one = builder.use_var(variables.counter_minus_one);
            let gc_live_present = builder.use_var(variables.gc_live_present);
            let gc_live = builder.use_var(variables.gc_live);
            emit_boundary_receipt(
                builder,
                BoundarySource {
                    runtime,
                    code,
                    frame,
                    boundary,
                    geometry,
                    site,
                    ordinal: site.ordinal,
                    before_steps: Some(before_steps),
                    after_steps: Some(after_steps),
                    fcalls: Some(after_fcalls),
                    counter: Some(counter),
                    next_counter: Some(counter_minus_one),
                    gc_live_present: Some(gc_live_present),
                    gc_live: Some(gc_live),
                    paid: true,
                    mode: NativeBorrowedLoopExit::Deopt as u32,
                    callback_kind: CALLBACK_BOUNDARY as u32,
                    source_calls,
                    return_result: true,
                },
            )?;
        }
    }
    Ok(())
}

fn emit_boundary_receipt(
    builder: &mut FunctionBuilder<'_>,
    boundary_source: BoundarySource<'_>,
) -> Result<(), BorrowedLoopEmitError> {
    let BoundarySource {
        runtime,
        code,
        frame,
        boundary,
        geometry,
        site,
        ordinal,
        before_steps,
        after_steps,
        fcalls,
        counter,
        next_counter,
        gc_live_present,
        gc_live,
        paid,
        mode,
        callback_kind,
        source_calls,
        return_result,
    } = boundary_source;
    let before_steps = before_steps.unwrap_or_else(|| {
        builder.ins().load(
            I32,
            MemFlagsData::new(),
            frame,
            geometry.slot_steps_before as i32,
        )
    });
    let after_steps = after_steps.unwrap_or(before_steps);
    let fcalls = fcalls.unwrap_or_else(|| {
        builder
            .ins()
            .load(I32, MemFlagsData::new(), frame, geometry.fcalls as i32)
    });
    emit_source_state(
        builder,
        frame,
        geometry,
        site,
        before_steps,
        after_steps,
        fcalls,
        counter,
        next_counter,
        gc_live_present,
        gc_live,
        paid,
    )?;
    let ordinal_value = builder.ins().iconst(I32, i64::from(ordinal));
    let kind = builder.ins().iconst(I32, i64::from(callback_kind));
    let mode_value = builder.ins().iconst(I32, i64::from(mode));
    let call = builder.ins().call(
        boundary,
        &[runtime, code, frame, ordinal_value, kind, mode_value],
    );
    source_calls.push(BorrowedLoopSourceCall {
        ordinal,
        call,
        callback_kind,
        detail: mode,
    });
    let result = builder.inst_results(call)[0];
    if return_result {
        builder.ins().return_(&[result]);
    }
    Ok(())
}

fn emit_source_state(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    geometry: &BorrowedLoopPrefixGeometry,
    site: &BorrowedLoopSite,
    before_steps: Value,
    after_steps: Value,
    fcalls: Value,
    counter: Option<Value>,
    next_counter: Option<Value>,
    gc_live_present: Option<Value>,
    gc_live: Option<Value>,
    paid: bool,
) -> Result<(), BorrowedLoopEmitError> {
    let ordinal = builder.ins().iconst(I32, i64::from(site.ordinal));
    store(builder, frame, geometry.source_ordinal, ordinal);
    let paid_present = builder.ins().iconst(I32, i64::from(paid));
    store(builder, frame, geometry.paid_present, paid_present);
    let debit = builder.ins().iconst(
        I32,
        if paid {
            i64::from(site.opcode_debit)
        } else {
            0
        },
    );
    store(builder, frame, geometry.paid_debit, debit);
    store(builder, frame, geometry.slot_steps_before, before_steps);
    store(builder, frame, geometry.slot_steps_after, after_steps);
    store(builder, frame, geometry.fcalls, fcalls);
    let (frame_kind, frame_slots) = frame_fields(site.pre_frame);
    let frame_kind = builder.ins().iconst(I32, i64::from(frame_kind));
    let frame_slots = builder.ins().iconst(I32, i64::from(frame_slots));
    store(builder, frame, geometry.logical_frame, frame_kind);
    store(builder, frame, geometry.logical_frame_slots, frame_slots);
    if let Some(value) = gc_live_present {
        store(builder, frame, geometry.gc_live_present, value);
    }
    if let Some(value) = gc_live {
        store(builder, frame, geometry.gc_live, value);
    }

    let mut mask = 0u32;
    let mut known_values = Vec::new();
    for index in 0..18usize {
        let register = if index < 16 {
            Register::X(index as u16)
        } else {
            Register::Y((index - 16) as u16)
        };
        match site.registers_before.value(register) {
            BorrowedLoopValue::Counter => {
                if let Some(value) = counter {
                    mask |= 1u32 << index;
                    known_values.push((index, value));
                }
            }
            BorrowedLoopValue::CounterMinusOne => {
                if let Some(value) = next_counter {
                    mask |= 1u32 << index;
                    known_values.push((index, value));
                }
            }
            BorrowedLoopValue::Literal(ModuleValue::Small(value)) => {
                mask |= 1u32 << index;
                let value = builder.ins().iconst(I64, value);
                known_values.push((index, value));
            }
            _ => {}
        }
    }
    let small_mask = builder.ins().iconst(I32, i64::from(mask));
    store(builder, frame, geometry.small_mask, small_mask);
    for (index, value) in known_values {
        builder.ins().store(
            MemFlagsData::new(),
            value,
            frame,
            (geometry.small_values + index * size_of::<i64>()) as i32,
        );
    }
    Ok(())
}

fn emit_generation_matches(
    builder: &mut FunctionBuilder<'_>,
    runtime: Value,
    code: Value,
    runtime_offset: usize,
    captured_offset: usize,
) -> Value {
    let pointer = builder
        .ins()
        .load(I64, MemFlagsData::new(), runtime, runtime_offset as i32);
    let captured = builder
        .ins()
        .load(I64, MemFlagsData::new(), code, captured_offset as i32);
    let current = builder.ins().atomic_load(I64, MemFlagsData::new(), pointer);
    builder.ins().icmp(IntCC::Equal, current, captured)
}

fn emit_budget_predicate(
    builder: &mut FunctionBuilder<'_>,
    fcalls: Value,
    steps: Value,
    pressure: Value,
    yield_enabled: Value,
) -> Value {
    let fcalls_exhausted = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThanOrEqual, fcalls, 0);
    let slot_exhausted = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        steps,
        i64::from(NATIVE_SLOT_STEP_CAP),
    );
    let pressure = builder.ins().icmp_imm(IntCC::NotEqual, pressure, 0);
    let enabled = builder.ins().icmp_imm(IntCC::NotEqual, yield_enabled, 0);
    let budget = builder.ins().bor(fcalls_exhausted, slot_exhausted);
    let budget = builder.ins().bor(budget, pressure);
    builder.ins().band(enabled, budget)
}

fn emit_capacity_predicate(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    geometry: &BorrowedLoopPrefixGeometry,
    slots: u16,
) -> Result<Value, BorrowedLoopEmitError> {
    let cap = builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        geometry.young_cap_words as i32,
    );
    let count = builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        geometry.young_count_words as i32,
    );
    let base = builder.ins().load(
        I64,
        MemFlagsData::new(),
        frame,
        geometry.base_stack_words as i32,
    );
    let allocation_words = u64::from(slots)
        .checked_add(1)
        .ok_or(BorrowedLoopEmitError::Unsupported)?;
    let allocation_words = builder.ins().iconst(I64, allocation_words as i64);
    let reserved = builder.ins().iconst(I64, 1);
    let non_heap = saturating_add_u64(builder, base, allocation_words);
    let non_heap = saturating_add_u64(builder, non_heap, reserved);
    let used = saturating_add_u64(builder, count, non_heap);
    let within_cap = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, used, cap);
    let no_cap = builder.ins().icmp_imm(IntCC::Equal, cap, 0);
    Ok(builder.ins().bor(no_cap, within_cap))
}

fn saturating_add_u64(builder: &mut FunctionBuilder<'_>, left: Value, right: Value) -> Value {
    let sum = builder.ins().iadd(left, right);
    let overflow = builder.ins().icmp(IntCC::UnsignedLessThan, sum, left);
    let saturated = builder.ins().iconst(I64, -1);
    builder.ins().select(overflow, saturated, sum)
}

fn emit_saturating_sub_i32(builder: &mut FunctionBuilder<'_>, value: Value, debit: u32) -> Value {
    if debit == 0 {
        return value;
    }
    let debit = i64::from(debit);
    let floor = i64::from(i32::MIN) + debit;
    let already_floor = builder.ins().icmp_imm(IntCC::SignedLessThan, value, floor);
    let subtract = builder.ins().iadd_imm(value, -debit);
    let floor = builder.ins().iconst(I32, i64::from(i32::MIN));
    builder.ins().select(already_floor, floor, subtract)
}

fn emit_saturating_add_u32(
    builder: &mut FunctionBuilder<'_>,
    value: Value,
    increment: u32,
) -> Value {
    if increment == 0 {
        return value;
    }
    let max = builder.ins().iconst(I32, -1);
    let threshold = builder
        .ins()
        .iconst(I32, i64::from(u32::MAX.saturating_sub(increment)));
    let saturates = builder
        .ins()
        .icmp(IntCC::UnsignedGreaterThan, value, threshold);
    let sum = builder.ins().iadd_imm(value, i64::from(increment));
    builder.ins().select(saturates, max, sum)
}

fn value_for_operand(
    builder: &mut FunctionBuilder<'_>,
    site: &dreamvm_native_statepoint::BorrowedLoopSite,
    operand: BorrowedLoopOperand,
    variables: &BodyVariables,
) -> Result<Value, BorrowedLoopEmitError> {
    match operand {
        BorrowedLoopOperand::Literal(ModuleValue::Small(value)) => {
            Ok(builder.ins().iconst(I64, value))
        }
        BorrowedLoopOperand::Register(register) => match site.registers_before.value(register) {
            BorrowedLoopValue::Counter => Ok(builder.use_var(variables.counter)),
            BorrowedLoopValue::CounterMinusOne => Ok(builder.use_var(variables.counter_minus_one)),
            _ => Err(BorrowedLoopEmitError::Unsupported),
        },
        _ => Err(BorrowedLoopEmitError::Unsupported),
    }
}

fn operand_is_proven_small(
    site: &dreamvm_native_statepoint::BorrowedLoopSite,
    operand: BorrowedLoopOperand,
) -> bool {
    match operand {
        BorrowedLoopOperand::Literal(ModuleValue::Small(_)) => true,
        BorrowedLoopOperand::Register(register) => matches!(
            site.registers_before.value(register),
            BorrowedLoopValue::Counter | BorrowedLoopValue::CounterMinusOne
        ),
        _ => false,
    }
}

fn target_ordinal(target: Option<BorrowedLoopTarget>) -> Result<u32, BorrowedLoopEmitError> {
    match target {
        Some(BorrowedLoopTarget::Site(ordinal)) => Ok(ordinal),
        _ => Err(BorrowedLoopEmitError::Unsupported),
    }
}

fn resolve_target(
    target: Option<BorrowedLoopTarget>,
    blocks: &[Block],
    fallback: Option<Block>,
) -> Result<Block, BorrowedLoopEmitError> {
    match target {
        Some(BorrowedLoopTarget::Site(ordinal)) => blocks
            .get(ordinal as usize)
            .copied()
            .ok_or(BorrowedLoopEmitError::Unsupported),
        Some(BorrowedLoopTarget::OriginalExit) | None => {
            fallback.ok_or(BorrowedLoopEmitError::Unsupported)
        }
    }
}

fn jump_target(
    builder: &mut FunctionBuilder<'_>,
    target: Option<BorrowedLoopTarget>,
    blocks: &[Block],
    fallback: Option<Block>,
) -> Result<(), BorrowedLoopEmitError> {
    let target = resolve_target(target, blocks, fallback)?;
    builder.ins().jump(target, &[]);
    Ok(())
}

fn frame_fields(frame: FrameState) -> (u32, u32) {
    match frame {
        FrameState::NoFrame => (0, 0),
        FrameState::Open { slots } => (1, u32::from(slots)),
    }
}

fn store(builder: &mut FunctionBuilder<'_>, base: Value, offset: usize, value: Value) {
    builder
        .ins()
        .store(MemFlagsData::new(), value, base, offset as i32);
}

struct BoundaryThunk {
    context: Context,
}

fn lower_boundary_thunk(mut context: Context) -> Result<BoundaryThunk, BorrowedLoopEmitError> {
    let geometry = borrowed_loop_prefix_geometry();
    context.func.signature = boundary_signature();
    let mut call_ext_signature = Signature::new(CallConv::SystemV);
    call_ext_signature.params.extend([AbiParam::new(I64); 3]);
    call_ext_signature.params.push(AbiParam::new(I32));
    call_ext_signature.returns.push(AbiParam::new(I32));
    let call_ext_signature = context.func.import_signature(call_ext_signature);
    let mut boundary_signature = Signature::new(CallConv::SystemV);
    boundary_signature.params.extend([AbiParam::new(I64); 3]);
    boundary_signature.params.extend([AbiParam::new(I32); 2]);
    boundary_signature.returns.push(AbiParam::new(I32));
    let boundary_signature = context.func.import_signature(boundary_signature);
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let call_ext = builder.create_block();
    let boundary = builder.create_block();
    let invalid = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params: [Value; 6] = builder
        .block_params(entry)
        .try_into()
        .map_err(|_| BorrowedLoopEmitError::Unsupported)?;
    let runtime = params[0];
    let code = params[1];
    let frame = params[2];
    let ordinal = params[3];
    let callback_kind = params[4];
    let detail = params[5];
    let is_call_ext = builder
        .ins()
        .icmp_imm(IntCC::Equal, callback_kind, CALLBACK_CALL_EXT);
    builder
        .ins()
        .brif(is_call_ext, call_ext, &[], boundary, &[]);

    builder.switch_to_block(call_ext);
    let callback = builder
        .ins()
        .load(I64, MemFlagsData::new(), runtime, geometry.call_ext as i32);
    let call = builder.ins().call_indirect(
        call_ext_signature,
        callback,
        &[runtime, code, frame, ordinal],
    );
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);

    builder.switch_to_block(boundary);
    let is_boundary = builder
        .ins()
        .icmp_imm(IntCC::Equal, callback_kind, CALLBACK_BOUNDARY);
    let dispatch = builder.create_block();
    builder.ins().brif(is_boundary, dispatch, &[], invalid, &[]);
    builder.switch_to_block(dispatch);
    let callback = builder
        .ins()
        .load(I64, MemFlagsData::new(), runtime, geometry.boundary as i32);
    let call = builder.ins().call_indirect(
        boundary_signature,
        callback,
        &[runtime, code, frame, ordinal, detail],
    );
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);
    builder.switch_to_block(invalid);
    let invalid = builder.ins().iconst(I32, STATUS_PROTOCOL_FAILURE);
    builder.ins().return_(&[invalid]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(BoundaryThunk { context })
}

struct EntryAdapter {
    context: Context,
}

fn lower_borrowed_loop_entry(
    mut context: Context,
    body: FuncRef,
) -> Result<EntryAdapter, BorrowedLoopEmitError> {
    let geometry = borrowed_loop_prefix_geometry();
    context.func.signature = entry_signature();
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let headers = builder.create_block();
    let inner_pointers = builder.create_block();
    let call = builder.create_block();
    let refused = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry).to_vec();
    let runtime = params[0];
    let code = params[1];
    let frame = params[2];
    let mut present = builder.ins().icmp_imm(IntCC::NotEqual, runtime, 0);
    for context in [code, frame] {
        let nonnull = builder.ins().icmp_imm(IntCC::NotEqual, context, 0);
        present = builder.ins().band(present, nonnull);
    }
    builder.ins().brif(present, headers, &[], refused, &[]);
    builder.switch_to_block(headers);
    let mut valid = check_header(
        &mut builder,
        runtime,
        AbiKind::RUNTIME_CTX,
        geometry.runtime,
    );
    for (pointer, kind, layout) in [
        (code, AbiKind::CODE_CTX, geometry.code),
        (frame, AbiKind::NATIVE_FRAME, geometry.frame),
    ] {
        let next = check_header(&mut builder, pointer, kind, layout);
        valid = builder.ins().band(valid, next);
    }
    builder.ins().brif(valid, inner_pointers, &[], refused, &[]);
    builder.switch_to_block(inner_pointers);
    let call_ext_pointer =
        builder
            .ins()
            .load(I64, MemFlagsData::new(), runtime, geometry.call_ext as i32);
    let mut pointers_valid = builder.ins().icmp_imm(IntCC::NotEqual, call_ext_pointer, 0);
    for (base, offset) in [
        (runtime, geometry.boundary),
        (runtime, geometry.code_epoch),
        (runtime, geometry.trace_pattern_generation),
        (code, geometry.packet),
        (frame, geometry.lender),
    ] {
        let pointer = builder
            .ins()
            .load(I64, MemFlagsData::new(), base, offset as i32);
        let nonnull = builder.ins().icmp_imm(IntCC::NotEqual, pointer, 0);
        pointers_valid = builder.ins().band(pointers_valid, nonnull);
    }
    builder.ins().brif(pointers_valid, call, &[], refused, &[]);
    builder.switch_to_block(call);
    let body_call = builder.ins().call(body, &[runtime, code, frame]);
    let result = builder.inst_results(body_call)[0];
    builder.ins().return_(&[result]);
    builder.switch_to_block(refused);
    let result = builder.ins().iconst(I32, STATUS_REFUSED);
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    Ok(EntryAdapter { context })
}

fn check_header(
    builder: &mut FunctionBuilder<'_>,
    address: Value,
    kind: AbiKind,
    layout: AbiLayout,
) -> Value {
    let magic = builder.ins().load(
        I64,
        MemFlagsData::new(),
        address,
        AbiHeader::magic_offset() as i32,
    );
    let mut valid =
        builder
            .ins()
            .icmp_imm(IntCC::Equal, magic, u64::from_le_bytes(ABI_MAGIC) as i64);
    for (offset, ty, expected) in [
        (AbiHeader::kind_offset(), I32, i64::from(kind.get())),
        (
            AbiHeader::version_offset() + AbiVersion::major_offset(),
            I16,
            3,
        ),
        (
            AbiHeader::version_offset() + AbiVersion::minor_offset(),
            I16,
            4,
        ),
        (
            AbiHeader::layout_offset() + AbiLayout::size_offset(),
            I32,
            i64::from(layout.size()),
        ),
        (
            AbiHeader::layout_offset() + AbiLayout::align_offset(),
            I32,
            i64::from(layout.align()),
        ),
    ] {
        let actual = builder
            .ins()
            .load(ty, MemFlagsData::new(), address, offset as i32);
        let matches = builder.ins().icmp_imm(IntCC::Equal, actual, expected);
        valid = builder.ins().band(valid, matches);
    }
    valid
}

//! Source-bound SSA execution for mixed Small and canonical CallExt loops.
//!
//! Scalar instructions execute in one generated loop. Canonical instructions
//! and all escapes return to the original interpreter lender at their exact
//! source and paid phase.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, Inst, InstBuilder, InstructionData, MemFlagsData, Opcode, Signature,
    Value, ValueDef,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{Linkage, Module, ModuleError};
use cranelift_object::ObjectModule;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, ModuleValue, Operand, Register};
use dreamvm_native_statepoint::{
    MixedScalarCandidate, MixedScalarLoopPlan, MixedScalarLoopRejection, TermControlFlow,
    TermControlOperation, prepare_mixed_scalar_loop_plan,
};

use super::mixed_scalar_loop_entry_adapter as abi;

const STEP_CAP: u32 = dreamvm_interp::NATIVE_SLOT_STEP_CAP;

#[derive(Debug, thiserror::Error)]
pub(crate) enum MixedScalarLoopLoweringError {
    #[error(transparent)]
    Source(#[from] MixedScalarLoopRejection),
    #[error("mixed scalar BIF does not have the supported arithmetic identity")]
    Bif,
    #[error("mixed scalar body has an inconsistent source or emitted receipt")]
    Semantic,
    #[error("mixed scalar body cannot reserve bounded lowering storage")]
    Storage,
    #[error("mixed scalar body has an unsupported object signature")]
    Signature,
    #[error(transparent)]
    Module(#[from] ModuleError),
    #[error(transparent)]
    Adapter(#[from] super::mixed_scalar_loop_entry_adapter::MixedScalarLoopEntryAdapterError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SmallOperand {
    Register(usize),
    Literal(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectOperation {
    Move {
        source: SmallOperand,
        destination: usize,
    },
    IsInteger {
        source: SmallOperand,
    },
    IsGe {
        left: SmallOperand,
        right: SmallOperand,
    },
    ExactEqual {
        left: SmallOperand,
        right: SmallOperand,
        negate: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SiteKind {
    Marker,
    Direct(DirectOperation),
    Canonical,
    CallExt,
    Return,
}

#[derive(Clone, Copy)]
struct HelperCall {
    instruction: Inst,
    mode: u32,
    argument: u32,
    ordinal: u32,
}

#[derive(Clone, Copy)]
struct SourceReceipt {
    ordinal: u32,
    block: Block,
    debit: u32,
    step_increment: Inst,
    poll_branch: Inst,
    epoch_load: Option<Value>,
}

#[derive(Clone, Copy)]
struct Vars {
    steps: Variable,
    fcalls: Variable,
    pressure: Variable,
    yield_enabled: Variable,
    mask: Variable,
    scalars: [Variable; 4],
}

/// A prepared source plan retained with its generated body and receipts.
pub(crate) struct MixedScalarLoopDraft {
    plan: MixedScalarLoopPlan,
    context: Context,
    helpers: Vec<HelperCall>,
    sources: Vec<SourceReceipt>,
    call_ext_calls: Vec<(u32, Inst)>,
    entry: Block,
}

impl MixedScalarLoopDraft {
    pub(crate) fn plan(&self) -> &MixedScalarLoopPlan {
        &self.plan
    }

    pub(crate) fn context(&self) -> &Context {
        &self.context
    }

    /// Check generated source coverage, helper roles, debit/step polls and
    /// required acquire loads against the retained original plan.
    pub(crate) fn verify_source_receipts(
        &self,
        module: &DreamModule,
        function: &FunctionIr,
    ) -> Result<(), MixedScalarLoopLoweringError> {
        if self.plan.sites().len() != self.sources.len()
            || self.plan.sites().len() != self.plan.term_control().sites().len()
            || function.entry != self.plan.term_control().execution().source.entry
            || function.arity != self.plan.term_control().execution().function.arity
            || self.context.func.signature.call_conv != CallConv::SystemV
            || self.context.func.signature.params.as_slice() != [AbiParam::new(I64); 3]
            || self.context.func.signature.returns.as_slice() != [AbiParam::new(I32)]
            || self.context.func.layout.entry_block() != Some(self.entry)
        {
            return Err(MixedScalarLoopLoweringError::Semantic);
        }
        let binding = self
            .plan
            .term_control()
            .execution()
            .bind(module)
            .map_err(|_| MixedScalarLoopLoweringError::Semantic)?;
        let mut actual_call_ext = Vec::new();
        actual_call_ext
            .try_reserve_exact(self.call_ext_calls.len())
            .map_err(|_| MixedScalarLoopLoweringError::Storage)?;
        for (ordinal, instruction) in &self.call_ext_calls {
            let Some(site) = self.plan.term_control().sites().get(*ordinal as usize) else {
                return Err(MixedScalarLoopLoweringError::Semantic);
            };
            if !matches!(
                site.flow,
                TermControlFlow::Operation {
                    operation: TermControlOperation::CallExt,
                    ..
                }
            ) || self.context.func.dfg.insts[*instruction].opcode() != Opcode::CallIndirect
            {
                return Err(MixedScalarLoopLoweringError::Semantic);
            }
            actual_call_ext.push(*ordinal);
        }
        actual_call_ext.sort_unstable();
        let planned_call_ext = self
            .plan
            .term_control()
            .sites()
            .iter()
            .enumerate()
            .filter_map(|(ordinal, site)| {
                matches!(
                    site.flow,
                    TermControlFlow::Operation {
                        operation: TermControlOperation::CallExt,
                        ..
                    }
                )
                .then_some(ordinal as u32)
            })
            .collect::<Vec<_>>();
        if actual_call_ext != planned_call_ext {
            return Err(MixedScalarLoopLoweringError::Semantic);
        }
        let indirect_calls = self
            .context
            .func
            .layout
            .blocks()
            .flat_map(|block| self.context.func.layout.block_insts(block))
            .filter(|instruction| {
                self.context.func.dfg.insts[*instruction].opcode() == Opcode::CallIndirect
            })
            .count();
        if indirect_calls != self.helpers.len() {
            return Err(MixedScalarLoopLoweringError::Semantic);
        }
        let entry_params = self.context.func.dfg.block_params(self.entry);
        for helper in &self.helpers {
            let InstructionData::CallIndirect { sig_ref, .. } =
                &self.context.func.dfg.insts[helper.instruction]
            else {
                return Err(MixedScalarLoopLoweringError::Semantic);
            };
            let args = self.context.func.dfg.inst_args(helper.instruction);
            let signature = &self.context.func.dfg.signatures[*sig_ref];
            if signature.call_conv != CallConv::SystemV
                || signature.params.as_slice()
                    != [
                        AbiParam::new(I64),
                        AbiParam::new(I64),
                        AbiParam::new(I64),
                        AbiParam::new(I32),
                        AbiParam::new(I32),
                    ]
                || signature.returns.as_slice() != [AbiParam::new(I32)]
                || args.len() != 6
                || args[1..4] != entry_params[..3]
                || constant_i32(&self.context, args[4]) != Some(helper.mode)
                || constant_i32(&self.context, args[5]) != Some(helper.argument)
                || helper.ordinal as usize >= self.sources.len()
            {
                return Err(MixedScalarLoopLoweringError::Semantic);
            }
        }
        for (ordinal, ((mixed, term), receipt)) in self
            .plan
            .sites()
            .iter()
            .zip(self.plan.term_control().sites())
            .zip(&self.sources)
            .enumerate()
        {
            if binding.resolve_instruction(term.source).is_none()
                || mixed.source != term.source
                || receipt.ordinal as usize != ordinal
                || receipt.debit != term.opcode_debit
                || receipt.block == self.entry
                || self.context.func.dfg.insts[receipt.step_increment].opcode() != Opcode::Iadd
                || self.context.func.dfg.insts[receipt.poll_branch].opcode() != Opcode::Brif
                || receipt.epoch_load.is_some() != term.poll_before_operation
                || receipt.epoch_load.is_some_and(|value| {
                    !matches!(
                        self.context.func.dfg.value_def(value),
                        ValueDef::Result(instruction, _)
                            if self.context.func.dfg.insts[instruction].opcode() == Opcode::AtomicLoad
                    )
                })
            {
                return Err(MixedScalarLoopLoweringError::Semantic);
            }
        }
        Ok(())
    }
}

/// Lower a complete closed mixed loop to one body function. Small values are
/// SSA shadows; unsupported runtime representations take the canonical source
/// callback after that source's exact debit and poll.
pub(crate) fn lower_mixed_scalar_loop(
    module: &DreamModule,
    function: &FunctionIr,
    bifs: &BifTable,
) -> Result<MixedScalarLoopDraft, MixedScalarLoopLoweringError> {
    let plan = prepare_mixed_scalar_loop_plan(module, function)?;
    let binding = plan
        .term_control()
        .execution()
        .bind(module)
        .map_err(|_| MixedScalarLoopLoweringError::Semantic)?;
    let mut kinds = Vec::new();
    kinds
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| MixedScalarLoopLoweringError::Storage)?;
    for (ordinal, site) in plan.sites().iter().enumerate() {
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(MixedScalarLoopLoweringError::Semantic)?;
        let term_site = plan
            .term_control()
            .sites()
            .get(ordinal)
            .ok_or(MixedScalarLoopLoweringError::Semantic)?;
        kinds.push(classify_source(
            instruction,
            site.scalar_candidate,
            term_site.flow,
            bifs,
        )?);
    }

    let mut context = Context::new();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 3]);
    context.func.signature.returns.push(AbiParam::new(I32));
    let mut helper_sig = Signature::new(CallConv::SystemV);
    helper_sig.params.extend([AbiParam::new(I64); 3]);
    helper_sig.params.extend([AbiParam::new(I32); 2]);
    helper_sig.returns.push(AbiParam::new(I32));
    let helper_sig = context.func.import_signature(helper_sig);

    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let mut helper_calls = Vec::new();
    helper_calls
        .try_reserve_exact(plan.sites().len().saturating_mul(3).saturating_add(1))
        .map_err(|_| MixedScalarLoopLoweringError::Storage)?;
    let mut call_ext_calls = Vec::new();
    call_ext_calls
        .try_reserve_exact(plan.call_ext_sites() as usize)
        .map_err(|_| MixedScalarLoopLoweringError::Storage)?;
    let mut source_receipts = Vec::new();
    source_receipts
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| MixedScalarLoopLoweringError::Storage)?;
    let entry = builder.create_block();
    let initialize = builder.create_block();
    let refuse_entry = builder.create_block();
    builder.append_block_param(refuse_entry, I32);
    let mut source_blocks = Vec::new();
    source_blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| MixedScalarLoopLoweringError::Storage)?;
    for _ in plan.sites() {
        source_blocks.push(builder.create_block());
    }
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let params = builder.block_params(entry);
    let runtime = params[0];
    let code = params[1];
    let frame = params[2];
    let geometry = abi::mixed_scalar_loop_prefix_geometry();
    let callback = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        runtime,
        offset(geometry.site)?,
    );
    let entry_call = emit_helper_call(
        &mut builder,
        helper_sig,
        callback,
        runtime,
        code,
        frame,
        abi::MIXED_MODE_ENTRY,
        plan.entry(),
    );
    helper_calls.push(HelperCall {
        instruction: entry_call,
        mode: abi::MIXED_MODE_ENTRY,
        argument: plan.entry(),
        ordinal: plan.entry(),
    });
    let entry_status = builder.inst_results(entry_call)[0];
    let is_continue = builder.ins().icmp_imm(
        IntCC::Equal,
        entry_status,
        i64::from(abi::MIXED_STATUS_CONTINUE),
    );
    builder.ins().brif(
        is_continue,
        initialize,
        &[],
        refuse_entry,
        &[BlockArg::from(entry_status)],
    );
    builder.switch_to_block(refuse_entry);
    let refuse_param = builder.block_params(refuse_entry)[0];
    builder.ins().return_(&[refuse_param]);

    builder.switch_to_block(initialize);
    let initial_steps = load(&mut builder, frame, geometry.slot_steps, I32)?;
    let initial_fcalls = load(&mut builder, frame, geometry.fcalls, I32)?;
    let initial_pressure = load(&mut builder, frame, geometry.young_pressure, I32)?;
    let initial_yield = load(&mut builder, frame, geometry.yield_enabled, I32)?;
    let initial_mask = load(&mut builder, frame, geometry.small_mask, I32)?;
    let steps = define_var(&mut builder, I32, initial_steps);
    let fcalls = define_var(&mut builder, I32, initial_fcalls);
    let pressure = define_var(&mut builder, I32, initial_pressure);
    let yield_enabled = define_var(&mut builder, I32, initial_yield);
    let mask = define_var(&mut builder, I32, initial_mask);
    let scalar_vars = core::array::from_fn(|_| builder.declare_var(I64));
    for (index, offset) in [
        geometry.small_x0,
        geometry.small_x1,
        geometry.small_y0,
        geometry.small_y1,
    ]
    .into_iter()
    .enumerate()
    {
        let initial = load(&mut builder, frame, offset, I64)?;
        builder.def_var(scalar_vars[index], initial);
    }
    let vars = Vars {
        steps,
        fcalls,
        pressure,
        yield_enabled,
        mask,
        scalars: scalar_vars,
    };
    builder
        .ins()
        .jump(source_blocks[plan.entry() as usize], &[]);

    for (ordinal, (mixed, term)) in plan
        .sites()
        .iter()
        .zip(plan.term_control().sites())
        .enumerate()
    {
        let ordinal_u32 =
            u32::try_from(ordinal).map_err(|_| MixedScalarLoopLoweringError::Storage)?;
        let source_block = source_blocks[ordinal];
        builder.switch_to_block(source_block);
        let kind = kinds[ordinal];
        let steps_before = builder.use_var(vars.steps);
        let fcalls_before = builder.use_var(vars.fcalls);
        let pressure_before = builder.use_var(vars.pressure);
        let enabled = builder.use_var(vars.yield_enabled);
        let steps_after = saturating_increment(&mut builder, steps_before)?;
        let fcalls_after = saturating_decrement(&mut builder, fcalls_before, term.opcode_debit);
        builder.def_var(vars.steps, steps_after.value);
        builder.def_var(vars.fcalls, fcalls_after);
        let poll_due = emit_budget_poll(
            &mut builder,
            enabled,
            fcalls_after,
            steps_after.value,
            pressure_before,
        );
        let epoch = if term.poll_before_operation {
            let address = builder.ins().load(
                I64,
                MemFlagsData::trusted(),
                runtime,
                offset(geometry.code_epoch)?,
            );
            let current = builder
                .ins()
                .atomic_load(I64, MemFlagsData::trusted(), address);
            let expected = builder.ins().load(
                I64,
                MemFlagsData::trusted(),
                code,
                offset(geometry.observed_epoch)?,
            );
            let changed = builder.ins().icmp(IntCC::NotEqual, current, expected);
            Some((current, changed))
        } else {
            None
        };
        let poll = if let Some((_, changed)) = epoch {
            builder.ins().bor(poll_due, changed)
        } else {
            poll_due
        };
        let poll_exit = builder.create_block();
        let execute = builder.create_block();
        let poll_branch = builder.ins().brif(poll, poll_exit, &[], execute, &[]);
        builder.switch_to_block(poll_exit);
        store_frame(
            &mut builder,
            frame,
            &geometry,
            ordinal_u32,
            term.opcode_debit,
            true,
            steps_before,
            fcalls_after,
            vars,
        )?;
        if epoch.is_some() {
            let budget_block = builder.create_block();
            let epoch_block = builder.create_block();
            builder
                .ins()
                .brif(poll_due, budget_block, &[], epoch_block, &[]);
            emit_exit_callback(
                &mut builder,
                budget_block,
                helper_sig,
                callback,
                runtime,
                code,
                frame,
                abi::MIXED_EXIT_BUDGET,
                ordinal_u32,
                term.opcode_debit,
                steps_before,
                fcalls_after,
                vars,
                &geometry,
                &mut helper_calls,
            )?;
            emit_exit_callback(
                &mut builder,
                epoch_block,
                helper_sig,
                callback,
                runtime,
                code,
                frame,
                abi::MIXED_EXIT_EPOCH,
                ordinal_u32,
                term.opcode_debit,
                steps_before,
                fcalls_after,
                vars,
                &geometry,
                &mut helper_calls,
            )?;
        } else {
            emit_exit_callback(
                &mut builder,
                poll_exit,
                helper_sig,
                callback,
                runtime,
                code,
                frame,
                abi::MIXED_EXIT_BUDGET,
                ordinal_u32,
                term.opcode_debit,
                steps_before,
                fcalls_after,
                vars,
                &geometry,
                &mut helper_calls,
            )?;
        }

        builder.switch_to_block(execute);
        let (operation_inst, canonical_call) = emit_operation(
            &mut builder,
            kind,
            term.flow,
            ordinal_u32,
            source_blocks.as_slice(),
            helper_sig,
            callback,
            runtime,
            code,
            frame,
            &geometry,
            steps_before,
            fcalls_after,
            term.opcode_debit,
            vars,
            &mut helper_calls,
            &mut call_ext_calls,
        )?;
        let receipt_epoch = epoch.map(|(load, _)| load);
        source_receipts.push(SourceReceipt {
            ordinal: ordinal_u32,
            block: source_block,
            debit: term.opcode_debit,
            step_increment: steps_after.instruction,
            poll_branch,
            epoch_load: receipt_epoch,
        });
        let _ = (mixed, operation_inst, canonical_call);
    }

    builder.seal_all_blocks();
    builder.finalize();
    let draft = MixedScalarLoopDraft {
        plan,
        context,
        helpers: helper_calls,
        sources: source_receipts,
        call_ext_calls,
        entry,
    };
    draft.verify_source_receipts(module, function)?;
    Ok(draft)
}

fn classify_source(
    instruction: &Instruction,
    candidate: Option<MixedScalarCandidate>,
    flow: TermControlFlow,
    bifs: &BifTable,
) -> Result<SiteKind, MixedScalarLoopLoweringError> {
    Ok(match instruction {
        Instruction::Label { .. }
        | Instruction::Line { .. }
        | Instruction::DebugLine { .. }
        | Instruction::FuncInfo { .. }
        | Instruction::Jump { .. } => SiteKind::Marker,
        Instruction::Move { src, dst } if candidate == Some(MixedScalarCandidate::Move) => {
            match (small_operand(src), register_index(*dst)) {
                (Some(source), Some(destination)) => SiteKind::Direct(DirectOperation::Move {
                    source,
                    destination,
                }),
                _ => SiteKind::Canonical,
            }
        }
        Instruction::IsInteger { src, .. }
            if candidate == Some(MixedScalarCandidate::IsInteger) =>
        {
            match scalar_operand(src) {
                Some(source) if has_failure(flow) => {
                    SiteKind::Direct(DirectOperation::IsInteger { source })
                }
                _ => SiteKind::Canonical,
            }
        }
        Instruction::IsGe { a, b, .. } if candidate == Some(MixedScalarCandidate::IsGe) => {
            match scalar_operands(a, b) {
                Some((left, right)) if has_failure(flow) => {
                    SiteKind::Direct(DirectOperation::IsGe { left, right })
                }
                _ => SiteKind::Canonical,
            }
        }
        Instruction::IsEqExact { a, b, .. } | Instruction::IsNeExact { a, b, .. }
            if candidate == Some(MixedScalarCandidate::ExactEquality) =>
        {
            match scalar_operands(a, b) {
                Some((left, right)) if has_failure(flow) => {
                    SiteKind::Direct(DirectOperation::ExactEqual {
                        left,
                        right,
                        negate: matches!(instruction, Instruction::IsNeExact { .. }),
                    })
                }
                _ => SiteKind::Canonical,
            }
        }
        Instruction::GcBif2 { bif, .. } if candidate == Some(MixedScalarCandidate::GcBif2) => {
            let entry = bifs
                .entry_view(*bif)
                .ok_or(MixedScalarLoopLoweringError::Bif)?;
            if entry.module != "erlang"
                || entry.arity != 2
                || !matches!(entry.function, "+" | "-")
                || entry.cost_model.constant() != Some(2)
            {
                return Err(MixedScalarLoopLoweringError::Bif);
            }
            SiteKind::Canonical
        }
        Instruction::CallExt { .. } => SiteKind::CallExt,
        Instruction::Return => SiteKind::Return,
        Instruction::Move { .. }
        | Instruction::IsInteger { .. }
        | Instruction::IsGe { .. }
        | Instruction::IsEqExact { .. }
        | Instruction::IsNeExact { .. }
        | Instruction::GcBif2 { .. }
        | Instruction::Allocate { .. }
        | Instruction::Deallocate { .. }
        | Instruction::CallOnly { .. } => SiteKind::Canonical,
        _ => {
            return Err(MixedScalarLoopLoweringError::Source(
                MixedScalarLoopRejection::Unsupported,
            ));
        }
    })
}

fn has_failure(flow: TermControlFlow) -> bool {
    matches!(
        flow,
        TermControlFlow::Operation {
            failure: Some(_),
            ..
        }
    )
}

fn scalar_operand(operand: &Operand) -> Option<SmallOperand> {
    match operand {
        Operand::Register(register) => register_index(*register).map(SmallOperand::Register),
        Operand::Literal(value) => match value.as_ref() {
            ModuleValue::Small(value) => Some(SmallOperand::Literal(*value)),
            _ => None,
        },
    }
}

fn small_operand(operand: &Operand) -> Option<SmallOperand> {
    scalar_operand(operand)
}
fn scalar_operands(a: &Operand, b: &Operand) -> Option<(SmallOperand, SmallOperand)> {
    Some((scalar_operand(a)?, scalar_operand(b)?))
}

fn register_index(register: Register) -> Option<usize> {
    match register {
        Register::X(0) => Some(0),
        Register::X(1) => Some(1),
        Register::Y(0) => Some(2),
        Register::Y(1) => Some(3),
        _ => None,
    }
}

fn offset(offset: usize) -> Result<i32, MixedScalarLoopLoweringError> {
    i32::try_from(offset).map_err(|_| MixedScalarLoopLoweringError::Signature)
}

fn load(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    offset: usize,
    ty: cranelift_codegen::ir::Type,
) -> Result<Value, MixedScalarLoopLoweringError> {
    Ok(builder
        .ins()
        .load(ty, MemFlagsData::trusted(), frame, self::offset(offset)?))
}

fn define_var(
    builder: &mut FunctionBuilder<'_>,
    ty: cranelift_codegen::ir::Type,
    value: Value,
) -> Variable {
    let var = builder.declare_var(ty);
    builder.def_var(var, value);
    var
}

struct Increment {
    value: Value,
    instruction: Inst,
}
fn saturating_increment(
    builder: &mut FunctionBuilder<'_>,
    current: Value,
) -> Result<Increment, MixedScalarLoopLoweringError> {
    let max = builder.ins().iconst(I32, i64::from(u32::MAX));
    let at_max = builder.ins().icmp(IntCC::Equal, current, max);
    let one = builder.ins().iconst(I32, 1);
    let increment = builder.ins().iadd(current, one);
    let value = builder.ins().select(at_max, current, increment);
    let instruction = match builder.func.dfg.value_def(increment) {
        ValueDef::Result(instruction, _) => instruction,
        _ => return Err(MixedScalarLoopLoweringError::Semantic),
    };
    Ok(Increment { value, instruction })
}

fn saturating_decrement(builder: &mut FunctionBuilder<'_>, current: Value, debit: u32) -> Value {
    if debit == 0 {
        return current;
    }
    let min = builder.ins().iconst(I32, i64::from(i32::MIN));
    let at_min = builder.ins().icmp(IntCC::Equal, current, min);
    let amount = builder.ins().iconst(I32, i64::from(debit));
    let subtract = builder.ins().isub(current, amount);
    builder.ins().select(at_min, current, subtract)
}

fn emit_budget_poll(
    builder: &mut FunctionBuilder<'_>,
    enabled: Value,
    fcalls: Value,
    steps: Value,
    pressure: Value,
) -> Value {
    let zero = builder.ins().iconst(I32, 0);
    let exhausted = builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, fcalls, zero);
    let cap = builder.ins().iconst(I32, i64::from(STEP_CAP));
    let capped = builder
        .ins()
        .icmp(IntCC::UnsignedGreaterThanOrEqual, steps, cap);
    let pressure = builder.ins().icmp(IntCC::NotEqual, pressure, zero);
    let budget = builder.ins().bor(exhausted, capped);
    let budget = builder.ins().bor(budget, pressure);
    let enabled = builder.ins().icmp(IntCC::NotEqual, enabled, zero);
    builder.ins().band(enabled, budget)
}

fn emit_helper_call(
    builder: &mut FunctionBuilder<'_>,
    signature: cranelift_codegen::ir::SigRef,
    callback: Value,
    runtime: Value,
    code: Value,
    frame: Value,
    mode: u32,
    argument: u32,
) -> Inst {
    let mode = builder.ins().iconst(I32, i64::from(mode));
    let argument = builder.ins().iconst(I32, i64::from(argument));
    builder
        .ins()
        .call_indirect(signature, callback, &[runtime, code, frame, mode, argument])
}

fn store_frame(
    builder: &mut FunctionBuilder<'_>,
    frame: Value,
    geometry: &abi::MixedScalarLoopPrefixGeometry,
    ordinal: u32,
    debit: u32,
    paid: bool,
    steps: Value,
    fcalls: Value,
    vars: Vars,
) -> Result<(), MixedScalarLoopLoweringError> {
    let source = builder.ins().iconst(I32, i64::from(ordinal));
    let debit_value = builder.ins().iconst(I32, i64::from(debit));
    let paid_value = builder.ins().iconst(I32, i64::from(u32::from(paid)));
    builder.ins().store(
        MemFlagsData::trusted(),
        source,
        frame,
        offset(geometry.source_ordinal)?,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        debit_value,
        frame,
        offset(geometry.paid_debit)?,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        paid_value,
        frame,
        offset(geometry.paid_present)?,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        steps,
        frame,
        offset(geometry.slot_steps)?,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        fcalls,
        frame,
        offset(geometry.fcalls)?,
    );
    for (var, field) in [
        (vars.pressure, geometry.young_pressure),
        (vars.yield_enabled, geometry.yield_enabled),
        (vars.mask, geometry.small_mask),
    ] {
        let value = builder.use_var(var);
        builder
            .ins()
            .store(MemFlagsData::trusted(), value, frame, offset(field)?);
    }
    for (var, field) in vars.scalars.into_iter().zip([
        geometry.small_x0,
        geometry.small_x1,
        geometry.small_y0,
        geometry.small_y1,
    ]) {
        let value = builder.use_var(var);
        builder
            .ins()
            .store(MemFlagsData::trusted(), value, frame, offset(field)?);
    }
    Ok(())
}

fn emit_exit_callback(
    builder: &mut FunctionBuilder<'_>,
    block: Block,
    signature: cranelift_codegen::ir::SigRef,
    callback: Value,
    runtime: Value,
    code: Value,
    frame: Value,
    exit: u32,
    ordinal: u32,
    debit: u32,
    steps: Value,
    fcalls: Value,
    vars: Vars,
    geometry: &abi::MixedScalarLoopPrefixGeometry,
    receipts: &mut Vec<HelperCall>,
) -> Result<(), MixedScalarLoopLoweringError> {
    builder.switch_to_block(block);
    store_frame(
        builder, frame, geometry, ordinal, debit, true, steps, fcalls, vars,
    )?;
    let call = emit_helper_call(
        builder,
        signature,
        callback,
        runtime,
        code,
        frame,
        abi::MIXED_MODE_BEFORE_INSTRUCTION_EXIT,
        exit,
    );
    receipts.push(HelperCall {
        instruction: call,
        mode: abi::MIXED_MODE_BEFORE_INSTRUCTION_EXIT,
        argument: exit,
        ordinal,
    });
    let status = builder.inst_results(call)[0];
    // Exit helpers must stop the current body. A Continue response is a broken
    // receipt because the source was already charged and is not replayable.
    let continued =
        builder
            .ins()
            .icmp_imm(IntCC::Equal, status, i64::from(abi::MIXED_STATUS_CONTINUE));
    let bad = builder.create_block();
    let return_status = builder.create_block();
    builder.ins().brif(continued, bad, &[], return_status, &[]);
    builder.switch_to_block(bad);
    let protocol = builder
        .ins()
        .iconst(I32, i64::from(abi::MIXED_STATUS_PROTOCOL_FAILURE));
    builder.ins().return_(&[protocol]);
    builder.switch_to_block(return_status);
    builder.ins().return_(&[status]);
    Ok(())
}

fn emit_operation(
    builder: &mut FunctionBuilder<'_>,
    kind: SiteKind,
    flow: TermControlFlow,
    ordinal: u32,
    source_blocks: &[Block],
    helper_sig: cranelift_codegen::ir::SigRef,
    callback: Value,
    runtime: Value,
    code: Value,
    frame: Value,
    geometry: &abi::MixedScalarLoopPrefixGeometry,
    steps_before: Value,
    fcalls_after: Value,
    debit: u32,
    vars: Vars,
    helpers: &mut Vec<HelperCall>,
    call_ext_calls: &mut Vec<(u32, Inst)>,
) -> Result<(Option<Inst>, Option<Inst>), MixedScalarLoopLoweringError> {
    if kind == SiteKind::Marker {
        let TermControlFlow::Direct(target) = flow else {
            return Err(MixedScalarLoopLoweringError::Semantic);
        };
        builder.ins().jump(
            *source_blocks
                .get(target as usize)
                .ok_or(MixedScalarLoopLoweringError::Semantic)?,
            &[],
        );
        return Ok((None, None));
    }
    let direct_operation = match kind {
        SiteKind::Direct(operation) => Some(operation),
        _ => None,
    };
    if let Some(operation) = direct_operation {
        let (candidate, values) = emit_direct_guard(builder, operation, vars.mask, vars.scalars)?;
        let direct = builder.create_block();
        let canonical = builder.create_block();
        builder.ins().brif(candidate, direct, &[], canonical, &[]);
        builder.switch_to_block(direct);
        let (success, failure) = flow_targets(flow);
        let success = success.ok_or(MixedScalarLoopLoweringError::Semantic)?;
        let result = emit_direct_operation(builder, operation, values, success, failure)?;
        match result {
            DirectResult::Jump(target) => {
                builder.ins().jump(
                    *source_blocks
                        .get(target as usize)
                        .ok_or(MixedScalarLoopLoweringError::Semantic)?,
                    &[],
                );
            }
            DirectResult::Branch(condition, success, failure) => {
                let success = *source_blocks
                    .get(success as usize)
                    .ok_or(MixedScalarLoopLoweringError::Semantic)?;
                let failure = *source_blocks
                    .get(failure as usize)
                    .ok_or(MixedScalarLoopLoweringError::Semantic)?;
                builder.ins().brif(condition, success, &[], failure, &[]);
            }
            DirectResult::Write { value, destination } => {
                write_shadow(builder, destination, value, vars.mask, vars.scalars);
                builder.ins().jump(
                    *source_blocks
                        .get(success as usize)
                        .ok_or(MixedScalarLoopLoweringError::Semantic)?,
                    &[],
                );
            }
        }
        builder.switch_to_block(canonical);
    }
    if matches!(kind, SiteKind::Direct(_))
        || kind == SiteKind::Canonical
        || kind == SiteKind::CallExt
        || kind == SiteKind::Return
    {
        let mode = if kind == SiteKind::CallExt {
            abi::MIXED_MODE_CALL_EXT
        } else {
            abi::MIXED_MODE_CANONICAL_SOURCE
        };
        let call = emit_canonical_callback(
            builder,
            mode,
            ordinal,
            flow,
            source_blocks,
            helper_sig,
            callback,
            runtime,
            code,
            frame,
            geometry,
            steps_before,
            fcalls_after,
            debit,
            vars,
            helpers,
            call_ext_calls,
        )?;
        return Ok((None, call));
    }
    Err(MixedScalarLoopLoweringError::Semantic)
}

enum DirectResult {
    Jump(u32),
    Branch(Value, u32, u32),
    Write { value: Value, destination: usize },
}

fn emit_direct_guard(
    builder: &mut FunctionBuilder<'_>,
    operation: DirectOperation,
    mask: Variable,
    scalars: [Variable; 4],
) -> Result<(Value, [Value; 2]), MixedScalarLoopLoweringError> {
    let (a, b) = match operation {
        DirectOperation::Move { source, .. } | DirectOperation::IsInteger { source } => {
            (source, None)
        }
        DirectOperation::IsGe { left, right } | DirectOperation::ExactEqual { left, right, .. } => {
            (left, Some(right))
        }
    };
    let (a_value, a_valid) = read_shadow(builder, a, mask, scalars);
    let (b_value, b_valid) = if let Some(b) = b {
        read_shadow(builder, b, mask, scalars)
    } else {
        (a_value, bool_const(builder, true))
    };
    let valid = builder.ins().band(a_valid, b_valid);
    Ok((valid, [a_value, b_value]))
}

fn bool_const(builder: &mut FunctionBuilder<'_>, value: bool) -> Value {
    builder.ins().iconst(I32, i64::from(u32::from(value)))
}

fn read_shadow(
    builder: &mut FunctionBuilder<'_>,
    operand: SmallOperand,
    mask: Variable,
    scalars: [Variable; 4],
) -> (Value, Value) {
    match operand {
        SmallOperand::Literal(value) => {
            (builder.ins().iconst(I64, value), bool_const(builder, true))
        }
        SmallOperand::Register(index) => {
            let mask_value = builder.use_var(mask);
            let bit = builder.ins().iconst(I32, 1i64 << index);
            let present = builder.ins().band(mask_value, bit);
            let zero = builder.ins().iconst(I32, 0);
            let valid = builder.ins().icmp(IntCC::NotEqual, present, zero);
            (builder.use_var(scalars[index]), valid)
        }
    }
}

fn emit_direct_operation(
    builder: &mut FunctionBuilder<'_>,
    operation: DirectOperation,
    values: [Value; 2],
    success: u32,
    failure: Option<u32>,
) -> Result<DirectResult, MixedScalarLoopLoweringError> {
    Ok(match operation {
        DirectOperation::Move { destination, .. } => DirectResult::Write {
            value: values[0],
            destination,
        },
        DirectOperation::IsInteger { .. } => DirectResult::Jump(success),
        DirectOperation::IsGe { .. } => DirectResult::Branch(
            builder
                .ins()
                .icmp(IntCC::SignedGreaterThanOrEqual, values[0], values[1]),
            success,
            failure.ok_or(MixedScalarLoopLoweringError::Semantic)?,
        ),
        DirectOperation::ExactEqual { negate, .. } => {
            let equal = builder.ins().icmp(IntCC::Equal, values[0], values[1]);
            let condition = if negate {
                builder.ins().bnot(equal)
            } else {
                equal
            };
            DirectResult::Branch(
                condition,
                success,
                failure.ok_or(MixedScalarLoopLoweringError::Semantic)?,
            )
        }
    })
}

fn write_shadow(
    builder: &mut FunctionBuilder<'_>,
    destination: usize,
    value: Value,
    mask: Variable,
    scalars: [Variable; 4],
) {
    builder.def_var(scalars[destination], value);
    let old_mask = builder.use_var(mask);
    let bit = builder.ins().iconst(I32, 1i64 << destination);
    let new_mask = builder.ins().bor(old_mask, bit);
    builder.def_var(mask, new_mask);
}

fn emit_canonical_callback(
    builder: &mut FunctionBuilder<'_>,
    mode: u32,
    ordinal: u32,
    flow: TermControlFlow,
    source_blocks: &[Block],
    helper_sig: cranelift_codegen::ir::SigRef,
    callback: Value,
    runtime: Value,
    code: Value,
    frame: Value,
    geometry: &abi::MixedScalarLoopPrefixGeometry,
    steps_before: Value,
    fcalls_after: Value,
    debit: u32,
    vars: Vars,
    helpers: &mut Vec<HelperCall>,
    call_ext_calls: &mut Vec<(u32, Inst)>,
) -> Result<Option<Inst>, MixedScalarLoopLoweringError> {
    store_frame(
        builder,
        frame,
        geometry,
        ordinal,
        debit,
        true,
        steps_before,
        fcalls_after,
        vars,
    )?;
    let call = emit_helper_call(
        builder, helper_sig, callback, runtime, code, frame, mode, ordinal,
    );
    helpers.push(HelperCall {
        instruction: call,
        mode,
        argument: ordinal,
        ordinal,
    });
    if mode == abi::MIXED_MODE_CALL_EXT {
        call_ext_calls.push((ordinal, call));
    }
    let status = builder.inst_results(call)[0];
    let continue_block = builder.create_block();
    let return_status = builder.create_block();
    let is_continue =
        builder
            .ins()
            .icmp_imm(IntCC::Equal, status, i64::from(abi::MIXED_STATUS_CONTINUE));
    builder
        .ins()
        .brif(is_continue, continue_block, &[], return_status, &[]);
    builder.switch_to_block(return_status);
    builder.ins().return_(&[status]);
    builder.switch_to_block(continue_block);
    let refreshed_steps = load(builder, frame, geometry.slot_steps, I32)?;
    let refreshed_fcalls = load(builder, frame, geometry.fcalls, I32)?;
    let refreshed_pressure = load(builder, frame, geometry.young_pressure, I32)?;
    let refreshed_yield = load(builder, frame, geometry.yield_enabled, I32)?;
    let refreshed_mask = load(builder, frame, geometry.small_mask, I32)?;
    builder.def_var(vars.steps, refreshed_steps);
    builder.def_var(vars.fcalls, refreshed_fcalls);
    builder.def_var(vars.pressure, refreshed_pressure);
    builder.def_var(vars.yield_enabled, refreshed_yield);
    builder.def_var(vars.mask, refreshed_mask);
    for (variable, field) in vars.scalars.into_iter().zip([
        geometry.small_x0,
        geometry.small_x1,
        geometry.small_y0,
        geometry.small_y1,
    ]) {
        let value = load(builder, frame, field, I64)?;
        builder.def_var(variable, value);
    }
    let source_value = load(builder, frame, geometry.source_ordinal, I32)?;
    let (success, failure) = flow_targets(flow);
    let Some(first) = success.or(failure) else {
        let protocol = builder
            .ins()
            .iconst(I32, i64::from(abi::MIXED_STATUS_PROTOCOL_FAILURE));
        builder.ins().return_(&[protocol]);
        return Ok(Some(call));
    };
    let first_block = *source_blocks
        .get(first as usize)
        .ok_or(MixedScalarLoopLoweringError::Semantic)?;
    if let Some(second) = failure.filter(|second| *second != first) {
        let second_block = *source_blocks
            .get(second as usize)
            .ok_or(MixedScalarLoopLoweringError::Semantic)?;
        let matches_first = builder
            .ins()
            .icmp_imm(IntCC::Equal, source_value, i64::from(first));
        let invalid = builder.create_block();
        builder
            .ins()
            .brif(matches_first, first_block, &[], invalid, &[]);
        builder.switch_to_block(invalid);
        let matches_second = builder
            .ins()
            .icmp_imm(IntCC::Equal, source_value, i64::from(second));
        let bad = builder.create_block();
        builder
            .ins()
            .brif(matches_second, second_block, &[], bad, &[]);
        builder.switch_to_block(bad);
        let protocol = builder
            .ins()
            .iconst(I32, i64::from(abi::MIXED_STATUS_PROTOCOL_FAILURE));
        builder.ins().return_(&[protocol]);
    } else {
        let matches = builder
            .ins()
            .icmp_imm(IntCC::Equal, source_value, i64::from(first));
        let bad = builder.create_block();
        builder.ins().brif(matches, first_block, &[], bad, &[]);
        builder.switch_to_block(bad);
        let protocol = builder
            .ins()
            .iconst(I32, i64::from(abi::MIXED_STATUS_PROTOCOL_FAILURE));
        builder.ins().return_(&[protocol]);
    }
    let _ = call_ext_calls;
    Ok(Some(call))
}

fn flow_targets(flow: TermControlFlow) -> (Option<u32>, Option<u32>) {
    match flow {
        TermControlFlow::Direct(target) => (Some(target), None),
        TermControlFlow::Operation {
            success, failure, ..
        } => (success, failure),
        TermControlFlow::BeforeInstructionEscape => (None, None),
    }
}

/// Emit the body, its local canonical-call thunk, and the public closed entry
/// into one object module. The retained plan is returned to the provider.
#[allow(
    clippy::result_large_err,
    reason = "retain the exact object-module and source-plan errors"
)]
pub(crate) fn emit_prepared_mixed_scalar_loop_definitions(
    object: &mut ObjectModule,
    mut draft: MixedScalarLoopDraft,
    entry_name: &str,
    body_name: &str,
    thunk_name: &str,
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<MixedScalarLoopPlan, MixedScalarLoopLoweringError> {
    draft.verify_source_receipts(module, function)?;
    let mut thunk_context = object.make_context();
    thunk_context.func.signature.call_conv = CallConv::SystemV;
    // Direct-call rewriting preserves the original indirect callee pointer as
    // the thunk's first argument, followed by the five helper arguments.
    thunk_context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    thunk_context
        .func
        .signature
        .params
        .extend([AbiParam::new(I32); 2]);
    thunk_context
        .func
        .signature
        .returns
        .push(AbiParam::new(I32));
    let thunk =
        object.declare_function(thunk_name, Linkage::Local, &thunk_context.func.signature)?;
    let thunk_ref = object.declare_func_in_func(thunk, &mut draft.context.func);
    for helper in &draft.helpers {
        let InstructionData::CallIndirect { args, .. } =
            draft.context.func.dfg.insts[helper.instruction]
        else {
            return Err(MixedScalarLoopLoweringError::Semantic);
        };
        draft.context.func.dfg.insts[helper.instruction] = InstructionData::Call {
            opcode: Opcode::Call,
            func_ref: thunk_ref,
            args,
        };
    }
    for (_, instruction) in &draft.call_ext_calls {
        if draft.context.func.dfg.insts[*instruction].opcode() != Opcode::Call {
            return Err(MixedScalarLoopLoweringError::Semantic);
        }
    }

    let body = object.declare_function(body_name, Linkage::Local, &draft.context.func.signature)?;
    let mut entry = super::mixed_scalar_loop_entry_adapter::emit_mixed_scalar_loop_entry_adapter(
        object, body, entry_name,
    )?;
    if entry.context.func.dfg.insts[entry.body_call].opcode() != Opcode::Call {
        return Err(MixedScalarLoopLoweringError::Semantic);
    }

    let helper_signature = thunk_context.func.import_signature({
        let mut signature = Signature::new(CallConv::SystemV);
        signature.params.extend([AbiParam::new(I64); 3]);
        signature.params.extend([AbiParam::new(I32); 2]);
        signature.returns.push(AbiParam::new(I32));
        signature
    });
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut thunk_context.func, &mut frontend);
    let block = builder.create_block();
    builder.append_block_params_for_function_params(block);
    builder.switch_to_block(block);
    let parameters: [Value; 6] = builder
        .block_params(block)
        .try_into()
        .map_err(|_| MixedScalarLoopLoweringError::Semantic)?;
    let geometry = abi::mixed_scalar_loop_prefix_geometry();
    let callback = builder.ins().load(
        I64,
        MemFlagsData::trusted(),
        parameters[0],
        offset(geometry.site)?,
    );
    let call = builder
        .ins()
        .call_indirect(helper_signature, callback, &parameters[1..]);
    let result = builder.inst_results(call)[0];
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();

    object.define_function(thunk, &mut thunk_context)?;
    object.define_function(body, &mut draft.context)?;
    object.define_function(entry.function, &mut entry.context)?;
    Ok(draft.plan)
}

fn constant_i32(context: &Context, value: Value) -> Option<u32> {
    let ValueDef::Result(instruction, _) = context.func.dfg.value_def(value) else {
        return None;
    };
    match context.func.dfg.insts[instruction] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits() as u32),
        _ => None,
    }
}

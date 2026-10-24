//! Actual fused small-integer bodies using execution-word banks and spills.
//!
//! All addresses here are Cranelift values supplied to an unpublished draft,
//! not Rust runtime pointer APIs. No persistent ABI or native product is
//! selected. Invocation still requires independently verified physical banks,
//! complete parent roots, exact code bindings and the production RunLease.

use std::collections::{BTreeMap, BTreeSet};

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I8, I32, I64};
use cranelift_codegen::ir::{
    AbiParam, Block, Inst, InstBuilder, InstructionData, MemFlagsData, Opcode, Value, ValueDef,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::StandardCost;
#[cfg(feature = "repeated-pure-forwarding-jit")]
use dreamvm_ir::CallTarget;
use dreamvm_ir::{
    CompilerExecutionIr, ControlFlowEdgeKind, DreamModule, ExecutionAction, ExecutionInstruction,
    FrameState, FunctionIr, Instruction, InstructionReachability, InstructionSite,
    InstructionSource, Label, Operand, Register,
};
use dreamvm_native_statepoint::{
    INTEGER_CURRENT_Y_WORDS, INTEGER_RUNNING_X_WORDS, IntegerRecursionBeforeInstructionEmission,
    IntegerRecursionBeforeInstructionRejection, IntegerRecursionBeforeInstructionSchema,
    IntegerRecursionInitialization, IntegerRecursionParentRejection, IntegerRecursionParentSchema,
    StatepointInterruptRule, StatepointLocation, StatepointLocationMutability,
    StatepointReductionRule, StatepointValue, StatepointValueLocation,
    StatepointValueRepresentation, StaticResumePoint,
    verify_integer_recursion_before_instruction_schema, verify_integer_recursion_parent_schema,
};
use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN, NIL_WORD, SMALL_TAG, TAG_MASK, TAG_SHIFT};

use super::{InitializedWords, RecursiveCallPublicationError, initialized_function_words};

#[path = "integer_machine_child.rs"]
mod machine_child;

const CONTINUATION_RECORD_BYTES: i64 = 16;
const MAX_CONTINUATION_RECORDS: i64 = 1 << 20;
const METADATA_REDUCTIONS: i32 = 0;
const METADATA_INTERRUPT: i32 = 8;
const METADATA_SOURCE: i32 = 16;
const METADATA_PARENT_COUNT: i32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum IntegerBodyExit {
    Return = 0,
    Yield = 1,
    Interrupt = 2,
    Deopt = 3,
    Refused = 4,
}

/// Facts from actual stores and actual generated reload arms at one body exit.
/// This is deliberately not a static or runtime statepoint certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerBodyPublication {
    pub(crate) source: InstructionSource,
    pub(crate) resume: StaticResumePoint,
    pub(crate) values: Vec<StatepointValueLocation>,
    pub(crate) reload: Vec<Register>,
    pub(crate) reload_block: Block,
    pub(crate) reload_loads: Vec<Inst>,
    pub(crate) reload_reductions: Inst,
    pub(crate) reload_parent_count: Inst,
    pub(crate) reload_branch: Inst,
    pub(crate) reduction: StatepointReductionRule,
    pub(crate) resume_target: Block,
    pub(crate) interrupt: Option<StatepointInterruptRule>,
}

/// One actual continuation push and its exact semantic call-return action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerBodyParent {
    pub(crate) action: ExecutionAction,
    pub(crate) saved_y: Register,
    pub(crate) record_words: u32,
    pub(crate) push_block: Block,
    pub(crate) term_store: Inst,
    pub(crate) saved_word: Value,
    pub(crate) coordinate_store: Inst,
    pub(crate) count_update: Inst,
    pub(crate) continuation_block: Block,
}

/// One publication actually emitted, including its physical store instructions.
/// Cold exits precede the source operation. Final returns have completed it
/// and deliberately have no reload arm or semantic resume coordinate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerBodyEmittedExit {
    pub(crate) source: InstructionSource,
    pub(crate) block: Block,
    pub(crate) exit: IntegerBodyExit,
    pub(crate) reload_block: Option<Block>,
    pub(crate) term_stores: Vec<(StatepointValueLocation, Inst, Value)>,
    pub(crate) normalization_stores: Vec<(Register, Inst)>,
    pub(crate) scalar_stores: [(i32, Inst); 4],
}

/// Actual loads that pop a parked parent. Their record layout is shared by
/// every push, while its semantic continuation comes from that push's action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerBodyParentRestore {
    pub(crate) source: InstructionSource,
    pub(crate) block: Block,
    pub(crate) term_load: Inst,
    pub(crate) coordinate_load: Inst,
    pub(crate) dispatch_branch: Inst,
}

/// A bounded canonical-bank load chain that deopts before unpacking a
/// non-Small word. These locators must agree with the actual guarded CFG.
pub(crate) struct IntegerBodyCanonicalInput {
    pub(crate) source: InstructionSource,
    pub(crate) input_block: Block,
    pub(crate) loads: Vec<Inst>,
    pub(crate) deopt: Block,
}

/// Actual branch joining a stored call-return coordinate to its semantic
/// target. This inventory makes the parent reload's dispatch independently
/// inspectable, rather than merely naming a plausible continuation block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerBodyParentDispatch {
    pub(crate) action: ExecutionAction,
    pub(crate) branch: Inst,
    pub(crate) target_block: Block,
}

/// Exact emitted debit before an unexecuted instruction. Native resume enters
/// after this instruction, never charges it a second time, and polls again.
pub(crate) struct IntegerBodyDebit {
    pub(crate) source: InstructionSource,
    pub(crate) amount: u32,
    pub(crate) instruction: Inst,
    pub(crate) after_debit: Block,
}

/// Actual generated source-bound BIF forwarding and its single semantic debit.
#[cfg(feature = "repeated-pure-forwarding-jit")]
pub(crate) struct IntegerBodyForwarding {
    pub(crate) source: InstructionSource,
    pub(crate) successor: InstructionSource,
    pub(crate) target_load: Inst,
    pub(crate) target: Value,
    pub(crate) target_guard: Inst,
    pub(crate) active_guard: Inst,
    pub(crate) field_loads: Vec<(usize, Inst)>,
    pub(crate) checks: Vec<Value>,
    pub(crate) trace_load: Inst,
    pub(crate) debugger_load: Inst,
    pub(crate) epoch_load: Inst,
    pub(crate) observer_guard: Inst,
    pub(crate) debit: Inst,
    pub(crate) debit_value: Value,
    pub(crate) guard: Value,
    pub(crate) guard_branch: Inst,
    pub(crate) accepted: Block,
    pub(crate) fallback: Block,
    pub(crate) arguments: [Value; 2],
    pub(crate) selected: Value,
    pub(crate) result: Value,
    pub(crate) live_x_after: u8,
    pub(crate) dead_x_values: Vec<Value>,
    pub(crate) successor_x: [Value; INTEGER_RUNNING_X_WORDS],
    pub(crate) successor_block: Block,
}

/// Shared invalid-input/invalid-coordinate exit. It reports scalar state only
/// and is never evidence of complete materialization or a resumable activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerBodyRefusal {
    pub(crate) block: Block,
    pub(crate) scalar_stores: [(i32, Inst); 4],
}

pub(crate) struct IntegerBodyDraft {
    pub(crate) context: Context,
    pub(crate) publications: Vec<IntegerBodyPublication>,
    pub(crate) parents: Vec<IntegerBodyParent>,
    pub(crate) parent_restores: Vec<IntegerBodyParentRestore>,
    pub(crate) parent_dispatches: Vec<IntegerBodyParentDispatch>,
    pub(crate) exits: Vec<IntegerBodyEmittedExit>,
    pub(crate) execution: Vec<CompilerExecutionIr>,
    pub(crate) initialization: Vec<IntegerRecursionInitialization>,
    pub(crate) debits: Vec<IntegerBodyDebit>,
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    pub(crate) forwardings: Vec<IntegerBodyForwarding>,
    pub(crate) refusal: IntegerBodyRefusal,
    pub(crate) defensive_refusal: IntegerBodyRefusal,
    pub(crate) parent_record_bytes: i64,
    pub(crate) max_parent_records: i64,
    pub(crate) running_x_words: u32,
    pub(crate) current_y_words: u32,
    /// Actual scalar SSA at block entry, checked against every CFG edge and
    /// the finite debit, parent and canonical reload transitions.
    pub(crate) scalar_entries: BTreeMap<Block, [Value; 2]>,
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    pub(crate) source_blocks: BTreeMap<usize, Block>,
    pub(crate) canonical_inputs: Vec<IntegerBodyCanonicalInput>,
}

impl IntegerBodyDraft {
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    pub(crate) fn live_x_after(&self, source: InstructionSource) -> Option<u8> {
        self.execution.iter().find_map(|execution| {
            if !execution
                .instructions()
                .iter()
                .any(|node| node.source == source)
            {
                return None;
            }
            let live_after = live_registers_after(execution);
            live_after.get(&source.offset.index()).map(x_register_mask)
        })
    }
}

impl IntegerBodyDraft {
    /// Validate original CLIF receipts before codegen mutates the Context, then
    /// move semantic storage into the packet retained beside the machine object.
    pub(crate) fn into_context_and_statepoints(
        self,
    ) -> Result<
        (
            Context,
            dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        ),
        IntegerRecursionBeforeInstructionRejection,
    > {
        if self.running_x_words != INTEGER_RUNNING_X_WORDS as u32
            || self.current_y_words != INTEGER_CURRENT_Y_WORDS as u32
            || self.parent_record_bytes != CONTINUATION_RECORD_BYTES
            || self.max_parent_records != MAX_CONTINUATION_RECORDS
        {
            return Err(IntegerRecursionBeforeInstructionRejection::Extent);
        }
        let ownership = self.before_instruction_schema()?.seal_ownership()?;
        let packet = ownership.attach_execution(self.execution)?;
        Ok((self.context, packet))
    }
    /// Exact source inventory for the emitted fact. Statepoints, actions and
    /// effects remain their owned IR meanings, including unresolved outcomes.
    pub(crate) fn semantic_site(&self, source: InstructionSource) -> Option<&ExecutionInstruction> {
        self.execution
            .iter()
            .flat_map(|execution| execution.instructions())
            .find(|node| node.source == source)
    }
    /// Required compiler join of actual cold publication, generated reload and
    /// subtraction instructions with exact current and parked-parent schemas.
    pub(crate) fn before_instruction_schema(
        &self,
    ) -> Result<
        IntegerRecursionBeforeInstructionSchema<'_>,
        IntegerRecursionBeforeInstructionRejection,
    > {
        use IntegerRecursionBeforeInstructionRejection as Error;
        self.verify_completed_returns()?;
        let function = &self.context.func;
        let mut emissions = Vec::new();
        emissions
            .try_reserve_exact(self.publications.len())
            .map_err(|_| Error::Allocation)?;
        for publication in &self.publications {
            let mut found_exit = false;
            let entry = function.layout.blocks().next().ok_or(Error::Publication)?;
            let parameters = function.dfg.block_params(entry);
            for exit in self.exits.iter().filter(|exit| {
                exit.source == publication.source && exit.exit != IntegerBodyExit::Return
            }) {
                found_exit = true;
                if exit.reload_block != Some(publication.reload_block)
                    || exit.term_stores.len() != publication.values.len()
                {
                    return Err(Error::Publication);
                }
                for ((value, store, word), expected) in
                    exit.term_stores.iter().zip(&publication.values)
                {
                    let InstructionData::Store { args, offset, .. } = function.dfg.insts[*store]
                    else {
                        return Err(Error::Publication);
                    };
                    let (base, expected_offset) = match value.location {
                        StatepointLocation::RunningXBank { index }
                            if usize::from(index) < INTEGER_RUNNING_X_WORDS =>
                        {
                            (parameters[0], i32::from(index) * 8)
                        }
                        StatepointLocation::ActivationWordSpill {
                            word,
                            representation: StatepointValueRepresentation::TermWord,
                            mutability: StatepointLocationMutability::Writable,
                        } if (word as usize) < INTEGER_CURRENT_Y_WORDS => {
                            (parameters[1], word as i32 * 8)
                        }
                        _ => return Err(Error::Publication),
                    };
                    if function.dfg.resolve_aliases(args[0]) != function.dfg.resolve_aliases(*word)
                    {
                        return Err(Error::Publication);
                    }
                    if value != expected
                        || function.layout.inst_block(*store) != Some(exit.block)
                        || args[1] != base
                        || i32::from(offset) != expected_offset
                    {
                        return Err(Error::Publication);
                    }
                }
                let initialized = self
                    .initialization
                    .iter()
                    .find_map(|proof| proof.at(exit.source))
                    .ok_or(Error::Binding)?;
                let node = self.semantic_site(exit.source).ok_or(Error::Binding)?;
                if let InstructionReachability::Reachable(state) = node.reachability
                    && let FrameState::Open { slots } = state.frame
                {
                    for index in 0..slots {
                        if !initialized.contains(Register::Y(index)) {
                            let word_proof = dreamvm_term::execution_word_proof();
                            let sentinel = word_proof.execution_bits(word_proof.non_value());
                            if !function.layout.block_insts(exit.block).any(|inst| matches!(function.dfg.insts[inst], InstructionData::Store { args, offset, .. }
                                if args[1] == parameters[1] && i32::from(offset) == i32::from(index) * 8 && integer_constant(function, args[0]) == Some(sentinel))) {
                                return Err(Error::Publication);
                            }
                        }
                    }
                }
                for (expected_offset, store) in exit.scalar_stores {
                    let InstructionData::Store { args, offset, .. } = function.dfg.insts[store]
                    else {
                        return Err(Error::Publication);
                    };
                    if function.layout.inst_block(store) != Some(exit.block)
                        || args[1] != parameters[4]
                        || i32::from(offset) != expected_offset
                    {
                        return Err(Error::Publication);
                    }
                    if expected_offset == METADATA_SOURCE
                        && integer_constant(function, args[0])
                            != Some(
                                selector_for(exit.source.offset.index())
                                    .map_err(|_| Error::Publication)?
                                    as u64,
                            )
                    {
                        return Err(Error::Publication);
                    }
                }
            }
            if !found_exit {
                continue;
            }
            if publication.reload.len() != publication.reload_loads.len() {
                return Err(Error::Publication);
            }
            for (register, load) in publication.reload.iter().zip(&publication.reload_loads) {
                let InstructionData::Load {
                    arg: base, offset, ..
                } = function.dfg.insts[*load]
                else {
                    return Err(Error::Publication);
                };
                let expected = match register {
                    Register::X(index) if usize::from(*index) < INTEGER_RUNNING_X_WORDS => {
                        i32::from(*index) * 8
                    }
                    Register::Y(index) if usize::from(*index) < INTEGER_CURRENT_Y_WORDS => {
                        i32::from(*index) * 8
                    }
                    _ => return Err(Error::Publication),
                };
                let expected_base = match register {
                    Register::X(_) => parameters[0],
                    Register::Y(_) => parameters[1],
                };
                if i32::from(offset) != expected || base != expected_base {
                    return Err(Error::Publication);
                }
            }
            let InstructionData::Jump { destination, .. } =
                &function.dfg.insts[publication.reload_branch]
            else {
                return Err(Error::Phase);
            };
            if destination.block(&function.dfg.value_lists) != publication.resume_target {
                return Err(Error::Phase);
            }
            let debit = self
                .debits
                .iter()
                .find(|debit| debit.source == publication.source);
            let paid_reductions = match debit {
                Some(debit) => {
                    let args = function.dfg.inst_args(debit.instruction);
                    if debit.amount == 0
                        || args.len() != 2
                        || function.dfg.insts[debit.instruction].opcode() != Opcode::Iadd
                        || integer_constant(function, args[1])
                            != Some((-i64::from(debit.amount)) as u64)
                        || publication.resume_target != debit.after_debit
                        || function.layout.inst_block(debit.instruction) == Some(debit.after_debit)
                        || publication.reduction
                            != StatepointReductionRule::ExactBefore(debit.amount)
                    {
                        return Err(Error::Phase);
                    }
                    Some(debit.amount)
                }
                None => {
                    if publication.reduction != StatepointReductionRule::NoAdditionalCharge {
                        return Err(Error::Phase);
                    }
                    None
                }
            };
            emissions.push(IntegerRecursionBeforeInstructionEmission {
                source: publication.source,
                locations: &publication.values,
                reload: &publication.reload,
                paid_reductions,
            });
        }
        if self
            .exits
            .iter()
            .filter(|exit| exit.exit != IntegerBodyExit::Return)
            .any(|exit| {
                !emissions
                    .iter()
                    .any(|emission| emission.source == exit.source)
            })
        {
            return Err(Error::Publication);
        }
        let parents = self.parent_schema().map_err(|error| match error {
            IntegerRecursionParentRejection::Allocation => Error::Allocation,
            _ => Error::Binding,
        })?;
        verify_integer_recursion_before_instruction_schema(
            &self.execution,
            &self.initialization,
            parents,
            &emissions,
        )
    }

    // The completed return is distinct from a before-instruction cold exit.
    // Qualify its actual store and terminal receipts before sealing the same
    // original Context that will be handed to machine emission.
    fn verify_completed_returns(&self) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use IntegerRecursionBeforeInstructionRejection as Error;
        let function = &self.context.func;
        let entry = function.layout.blocks().next().ok_or(Error::Publication)?;
        let parameters = function.dfg.block_params(entry);
        for exit in self
            .exits
            .iter()
            .filter(|exit| exit.exit == IntegerBodyExit::Return)
        {
            let node = self.semantic_site(exit.source).ok_or(Error::Binding)?;
            if !node
                .actions()
                .iter()
                .any(|action| action.kind == ControlFlowEdgeKind::Return)
                || exit.reload_block.is_some()
                || !exit.term_stores.iter().any(|(value, _, _)| {
                    value.value == StatepointValue::TermRegister(Register::X(0))
                })
            {
                return Err(Error::Publication);
            }
            let publication = self
                .publications
                .iter()
                .find(|site| site.source == exit.source)
                .ok_or(Error::Binding)?;
            if exit.term_stores.len() != publication.values.len() {
                return Err(Error::Publication);
            }
            for ((value, store, word), expected) in exit.term_stores.iter().zip(&publication.values)
            {
                let InstructionData::Store { args, offset, .. } = function.dfg.insts[*store] else {
                    return Err(Error::Publication);
                };
                let (base, position) = match value.location {
                    StatepointLocation::RunningXBank { index }
                        if usize::from(index) < INTEGER_RUNNING_X_WORDS =>
                    {
                        (parameters[0], i32::from(index) * 8)
                    }
                    StatepointLocation::ActivationWordSpill { word, .. }
                        if (word as usize) < INTEGER_CURRENT_Y_WORDS =>
                    {
                        (parameters[1], word as i32 * 8)
                    }
                    _ => return Err(Error::Publication),
                };
                if value != expected
                    || function.layout.inst_block(*store) != Some(exit.block)
                    || args[1] != base
                    || i32::from(offset) != position
                    || function.dfg.resolve_aliases(args[0]) != function.dfg.resolve_aliases(*word)
                {
                    return Err(Error::Publication);
                }
            }
            for (position, store) in exit.scalar_stores {
                let InstructionData::Store { args, offset, .. } = function.dfg.insts[store] else {
                    return Err(Error::Publication);
                };
                if function.layout.inst_block(store) != Some(exit.block)
                    || args[1] != parameters[4]
                    || i32::from(offset) != position
                {
                    return Err(Error::Publication);
                }
                if position == METADATA_SOURCE
                    && integer_constant(function, args[0])
                        != Some(
                            selector_for(exit.source.offset.index())
                                .map_err(|_| Error::Publication)?
                                as u64,
                        )
                {
                    return Err(Error::Publication);
                }
                if position == METADATA_INTERRUPT && args[0] != parameters[6] {
                    return Err(Error::Publication);
                }
            }
            let terminal = function
                .layout
                .block_insts(exit.block)
                .next_back()
                .ok_or(Error::Publication)?;
            let results = function.dfg.inst_args(terminal);
            if function.dfg.insts[terminal].opcode() != Opcode::Return
                || results.len() != 1
                || integer_constant(function, results[0]) != Some(0)
            {
                return Err(Error::Publication);
            }
            let debit = self
                .debits
                .iter()
                .find(|debit| debit.source == exit.source)
                .ok_or(Error::Phase)?;
            if debit.amount != StandardCost::cost(&Instruction::Return) {
                return Err(Error::Phase);
            }
            // The ordinary publication loop independently checks this site's
            // subtraction and after-debit reload branch below.
        }
        Ok(())
    }

    /// Join actual emitted parent stores, loads and dispatch with the canonical
    /// repeated-record schema. This is a required compiler construction gate;
    /// it supplies no current-frame or whole-function statepoint certificate.
    pub(crate) fn parent_schema(
        &self,
    ) -> Result<IntegerRecursionParentSchema<'_>, IntegerRecursionParentRejection> {
        let function = &self.context.func;
        let mut actions = Vec::new();
        actions
            .try_reserve_exact(self.parents.len())
            .map_err(|_| IntegerRecursionParentRejection::Allocation)?;
        for parent in &self.parents {
            let InstructionData::Store {
                args: term_args,
                offset: term_offset,
                ..
            } = function.dfg.insts[parent.term_store]
            else {
                return Err(IntegerRecursionParentRejection::Layout);
            };
            let InstructionData::Store {
                args: coordinate_args,
                offset: coordinate_offset,
                ..
            } = function.dfg.insts[parent.coordinate_store]
            else {
                return Err(IntegerRecursionParentRejection::Layout);
            };
            let target = parent
                .action
                .target
                .ok_or(IntegerRecursionParentRejection::Semantic)?;
            if i32::from(term_offset) != 0
                || i32::from(coordinate_offset) != 8
                || term_args[1] != coordinate_args[1]
                || function.layout.inst_block(parent.term_store) != Some(parent.push_block)
                || function.layout.inst_block(parent.coordinate_store) != Some(parent.push_block)
                || function.dfg.resolve_aliases(term_args[0])
                    != function.dfg.resolve_aliases(parent.saved_word)
                || integer_constant(function, coordinate_args[0])
                    != Some(
                        selector_for(target.offset().index())
                            .map_err(|_| IntegerRecursionParentRejection::Coordinate)?
                            as u64,
                    )
            {
                return Err(IntegerRecursionParentRejection::Layout);
            }
            let dispatch = self
                .parent_dispatches
                .iter()
                .find(|dispatch| dispatch.action == parent.action)
                .ok_or(IntegerRecursionParentRejection::ActionInventory)?;
            let InstructionData::Brif { blocks, .. } = &function.dfg.insts[dispatch.branch] else {
                return Err(IntegerRecursionParentRejection::Layout);
            };
            if blocks[0].block(&function.dfg.value_lists) != parent.continuation_block
                || dispatch.target_block != parent.continuation_block
            {
                return Err(IntegerRecursionParentRejection::Layout);
            }
            actions.push(&parent.action);
        }
        if self.parent_dispatches.len() != self.parents.len() {
            return Err(IntegerRecursionParentRejection::ActionInventory);
        }
        for restore in &self.parent_restores {
            let InstructionData::Load {
                arg: term_base,
                offset: term_offset,
                ..
            } = function.dfg.insts[restore.term_load]
            else {
                return Err(IntegerRecursionParentRejection::Layout);
            };
            let InstructionData::Load {
                arg: coordinate_base,
                offset: coordinate_offset,
                ..
            } = function.dfg.insts[restore.coordinate_load]
            else {
                return Err(IntegerRecursionParentRejection::Layout);
            };
            if term_base != coordinate_base
                || i32::from(term_offset) != 0
                || i32::from(coordinate_offset) != 8
                || function.layout.inst_block(restore.term_load) != Some(restore.block)
                || function.layout.inst_block(restore.coordinate_load) != Some(restore.block)
            {
                return Err(IntegerRecursionParentRejection::Layout);
            }
        }
        if !self.parents.is_empty() && self.parent_restores.is_empty() {
            return Err(IntegerRecursionParentRejection::ActionInventory);
        }
        let words = u32::try_from(self.parent_record_bytes / 8)
            .map_err(|_| IntegerRecursionParentRejection::Layout)?;
        if self.parent_record_bytes % 8 != 0 {
            return Err(IntegerRecursionParentRejection::Layout);
        }
        let maximum = u32::try_from(self.max_parent_records)
            .map_err(|_| IntegerRecursionParentRejection::Bound)?;
        verify_integer_recursion_parent_schema(&self.execution, &actions, words, maximum)
    }
}

#[derive(Clone, Copy)]
struct Site {
    source: InstructionSource,
    initialized: InitializedWords,
    y_words: u16,
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    live_x_after: u8,
}

#[cfg(feature = "repeated-pure-forwarding-jit")]
fn live_registers_after(execution: &CompilerExecutionIr) -> BTreeMap<usize, BTreeSet<Register>> {
    let instructions = execution.instructions();
    let by_source: BTreeMap<_, _> = instructions
        .iter()
        .enumerate()
        .map(|(index, node)| (node.source.offset.index(), index))
        .collect();
    let mut live_in = vec![BTreeSet::new(); instructions.len()];
    loop {
        let mut changed = false;
        for (index, node) in instructions.iter().enumerate().rev() {
            let mut input = BTreeSet::new();
            for action in node.actions() {
                if let Some(target) = action
                    .target
                    .map(|coordinate| coordinate.source())
                    .and_then(|source| by_source.get(&source.offset.index()).copied())
                {
                    input.extend(live_in[target].iter().copied());
                }
            }
            for definition in node.term_definitions() {
                input.remove(definition);
            }
            input.extend(node.term_uses().iter().copied());
            if input != live_in[index] {
                live_in[index] = input;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    instructions
        .iter()
        .map(|node| {
            let live_after = node
                .actions()
                .iter()
                .filter_map(|action| action.target.map(|coordinate| coordinate.source()))
                .filter_map(|source| by_source.get(&source.offset.index()).copied())
                .flat_map(|target| live_in[target].iter().copied())
                .collect();
            (node.source.offset.index(), live_after)
        })
        .collect()
}

#[cfg(feature = "repeated-pure-forwarding-jit")]
fn x_register_mask(registers: &BTreeSet<Register>) -> u8 {
    registers.iter().fold(0, |live, register| match register {
        Register::X(index) if usize::from(*index) < INTEGER_RUNNING_X_WORDS => {
            live | (1u8 << usize::from(*index))
        }
        _ => live,
    })
}

struct Variables {
    tagged_words: bool,
    x: [Variable; INTEGER_RUNNING_X_WORDS],
    used_x: [bool; INTEGER_RUNNING_X_WORDS],
    y: [Variable; INTEGER_CURRENT_Y_WORDS],
    reductions: Variable,
    parent_count: Variable,
    scalar_entries: std::cell::RefCell<BTreeMap<Block, [Value; 2]>>,
}

fn switch_to_block(builder: &mut FunctionBuilder<'_>, block: Block, variables: &Variables) {
    builder.switch_to_block(block);
    {
        let state = [
            builder.use_var(variables.reductions),
            builder.use_var(variables.parent_count),
        ];
        variables.scalar_entries.borrow_mut().insert(block, state);
    }
}

#[derive(Clone, Copy)]
struct Inputs {
    x: Value,
    y: Value,
    parents: Value,
    capacity: Value,
    metadata: Value,
    observed: Value,
    interrupt: Value,
    runtime_context: Value,
    code_context: Value,
    frame_context: Value,
}

/// Lower the full selected SCC body, including recursion pushes and returns.
///
/// Private draft parameters are X bank, current Y spill, parent records,
/// parent-record capacity, scalar output metadata, remaining reductions,
/// observed interrupt epoch, aligned AtomicU64 interrupt address, resume
/// selector and existing parent count. Selector zero means fresh entry;
/// each generated resume arm uses its exact source offset plus one. It is a
/// compiler-local encoding, not a serialized native ABI or a lifetime key.
pub(crate) fn lower_integer_body(
    module: &DreamModule,
    head: &FunctionIr,
    members: &[Label],
    instructions: &[Instruction],
    source_ips: &[usize],
    bif_table: &BifTable,
    call_conv: CallConv,
) -> Result<IntegerBodyDraft, RecursiveCallPublicationError> {
    if instructions.len() != source_ips.len()
        || instructions.is_empty()
        || !(1..=2).contains(&head.arity)
    {
        return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
    }
    let mut sites = BTreeMap::new();
    let mut executions = Vec::new();
    let mut initializations = Vec::new();
    let mut parent_actions = BTreeMap::new();
    for member in members {
        let function = module
            .functions
            .iter()
            .find(|function| function.entry == *member)
            .ok_or(RecursiveCallPublicationError::NonmemberCall)?;
        if !(1..=2).contains(&function.arity) {
            return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
        }
        let facts = module
            .analyze_function(function)
            .map_err(|_| RecursiveCallPublicationError::Semantic)?;
        let initialization = initialized_function_words(module, function, &facts)?;
        let execution = facts.compiler_execution_ir();
        #[cfg(feature = "repeated-pure-forwarding-jit")]
        let live_after = live_registers_after(&execution);
        executions
            .try_reserve(1)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        for node in execution.instructions() {
            let Some(initialized) = initialization.proof.at(node.source) else {
                continue;
            };
            let InstructionReachability::Reachable(state) = &node.reachability else {
                return Err(RecursiveCallPublicationError::Semantic);
            };
            if node
                .term_uses()
                .iter()
                .any(|register| !initialized.contains(*register))
            {
                return Err(RecursiveCallPublicationError::UninitializedWord);
            }
            let y_words = match state.frame {
                FrameState::NoFrame => 0,
                FrameState::Open {
                    slots: slots @ 0..=2,
                } => slots,
                _ => return Err(RecursiveCallPublicationError::UnsupportedIntegerBody),
            };
            if state.active_handler.is_some() {
                return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
            }
            sites.insert(
                node.source.offset.index(),
                Site {
                    source: node.source,
                    initialized,
                    y_words,
                    #[cfg(feature = "repeated-pure-forwarding-jit")]
                    live_x_after: live_after
                        .get(&node.source.offset.index())
                        .map(x_register_mask)
                        .unwrap_or_default(),
                },
            );
            for action in node.actions() {
                if matches!(
                    action.kind,
                    ControlFlowEdgeKind::CallReturn {
                        target: dreamvm_ir::CallTarget::Local { .. }
                    }
                ) {
                    parent_actions.insert(node.source.offset.index(), action.clone());
                }
            }
        }
        initializations
            .try_reserve(1)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        initializations.push(initialization.proof);
        executions.push(execution);
    }
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    let forwarding_sites: BTreeMap<usize, (dreamvm_term::BifRef, usize)> = executions
        .iter()
        .flat_map(|execution| execution.instructions())
        .filter_map(|node| {
            if !matches!(
                module.instructions.get(node.source.offset.index()),
                Some(Instruction::CallExt { arity: 2, .. })
            ) {
                return None;
            }
            node.actions()
                .iter()
                .find_map(|action| {
                    let ControlFlowEdgeKind::CallReturn {
                        target: CallTarget::External { target },
                    } = &action.kind
                    else {
                        return None;
                    };
                    if target.arity != 2 {
                        return None;
                    }
                    let bif = bif_table.lookup(
                        target.module.as_str(),
                        target.function.as_str(),
                        target.arity,
                    )?;
                    if !bif_table.is_selected_argument_forwarding(bif) {
                        return None;
                    }
                    if !bif_table
                        .entry_view(bif)
                        .is_some_and(|entry| entry.cost_model.constant().is_some())
                    {
                        return None;
                    }
                    let successor = action.target?.offset().index();
                    (node.source.offset.index().checked_add(1) == Some(successor)
                        && node.source.function == action.target?.function())
                    .then_some((bif, successor))
                })
                .map(|(bif, successor)| (node.source.offset.index(), (bif, successor)))
        })
        .collect();
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    let forwarding_successors: BTreeSet<usize> = forwarding_sites
        .values()
        .map(|(_, successor)| *successor)
        .collect();
    let mut publication_sources = BTreeSet::new();
    let mut external_successors = BTreeSet::new();
    for (instruction, &ip) in instructions.iter().zip(source_ips) {
        if sites.contains_key(&ip)
            && matches!(
                instruction,
                Instruction::CallExt { .. }
                    | Instruction::BsStartMatch3 { .. }
                    | Instruction::BsStartMatch4 { .. }
                    | Instruction::BsMatch { .. }
            )
        {
            let successor = ip
                .checked_add(1)
                .ok_or(RecursiveCallPublicationError::Offset)?;
            let next = source_ips
                .iter()
                .position(|source| *source == successor)
                .ok_or(RecursiveCallPublicationError::Semantic)?;
            if StandardCost::cost(&instructions[next]) != 0 {
                return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
            }
            external_successors.insert(successor);
        }
    }
    let mut local_by_ip = BTreeMap::new();
    let mut label_ips = BTreeMap::new();
    for (local, (instruction, &ip)) in instructions.iter().zip(source_ips).enumerate() {
        local_by_ip.insert(ip, local);
        if let Instruction::Label { n } = instruction {
            label_ips.insert(Label(*n), ip);
        }
        if !sites.contains_key(&ip) {
            continue;
        }
        validate_integer_instruction(instruction, bif_table)?;
        if matches!(
            instruction,
            Instruction::Call { .. }
                | Instruction::CallOnly { .. }
                | Instruction::CallExt { .. }
                | Instruction::CallExtOnly { .. }
                | Instruction::Return
                | Instruction::GcBif2 { .. }
                | Instruction::Bif2 { .. }
                | Instruction::IsInteger { .. }
                | Instruction::IsEqExact { .. }
                | Instruction::IsGe { .. }
                | Instruction::IsLt { .. }
                | Instruction::SelectVal { .. }
                | Instruction::BsStartMatch3 { .. }
                | Instruction::BsStartMatch4 { .. }
                | Instruction::BsMatch { .. }
                | Instruction::Move {
                    src: Operand::Literal(_),
                    ..
                }
        ) {
            publication_sources.insert(ip);
        }
    }
    publication_sources.extend(external_successors.iter().copied());
    for instruction in instructions {
        if let Instruction::BsMatch { fail, .. } = instruction
            && let Some(ip) = label_ips.get(fail)
            && sites.contains_key(ip)
        {
            publication_sources.insert(*ip);
        }
    }
    // Internal backward branches can form an uncharged loop. The initial
    // integer product admits recursion only through the charged call/return
    // boundaries; a broader body requires independent bounded-step accounting.
    for (instruction, &ip) in instructions.iter().zip(source_ips) {
        if !sites.contains_key(&ip) {
            continue;
        }
        let reject = |label: &Label| {
            label_ips
                .get(label)
                .is_some_and(|target| sites.contains_key(target) && *target <= ip)
        };
        let backwards = match instruction {
            Instruction::Jump { label } => reject(label),
            Instruction::IsInteger { fail, .. }
            | Instruction::IsEqExact { fail, .. }
            | Instruction::IsGe { fail, .. }
            | Instruction::IsLt { fail, .. } => reject(fail),
            Instruction::SelectVal { fail, cases, .. } => {
                reject(fail) || cases.iter().any(|(_, label)| reject(label))
            }
            _ => false,
        };
        if backwards {
            return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
        }
    }
    reject_unpolled_cycles(module, &executions, &sites)?;
    let entry_ip = *module
        .label_offsets
        .get(&head.entry)
        .ok_or(RecursiveCallPublicationError::Semantic)?;
    // Keep the existing efficient scalar SSA for pure integer groups. The
    // external ABI and all published banks still contain canonical words.
    let tagged_words = instructions.iter().any(|instruction| {
        matches!(
            instruction,
            Instruction::Call { arity: 2, .. }
                | Instruction::CallExt { .. }
                | Instruction::CallExtOnly { .. }
                | Instruction::BsStartMatch3 { .. }
                | Instruction::BsStartMatch4 { .. }
                | Instruction::BsMatch { .. }
        ) || matches!(instruction, Instruction::Move { src: Operand::Literal(value), .. }
            if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Nil))
    });
    if !tagged_words {
        // Fresh non-Small inputs stop at the genuine entry before any work.
        publication_sources.insert(entry_ip);
    }
    let mut context = Context::new();
    context.func.signature.call_conv = call_conv;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); super::entry_adapter::INTEGER_BODY_ARGUMENTS]);
    context.func.signature.returns.push(AbiParam::new(I32));
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let mut pending_exits = Vec::new();
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    let mut forwardings = Vec::new();
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    let mut source_x_entries = BTreeMap::new();
    let entry = builder.create_block();
    let fresh = builder.create_block();
    let resume_dispatch = builder.create_block();
    let refused = builder.create_block();
    let defensive_refused = builder.create_block();
    let return_dispatch = builder.create_block();
    builder.append_block_param(return_dispatch, I64);
    let blocks: BTreeMap<_, _> = sites
        .keys()
        .filter(|ip| local_by_ip.contains_key(ip))
        .map(|&ip| (ip, builder.create_block()))
        .collect();
    let reload_blocks: BTreeMap<_, _> = publication_sources
        .iter()
        .map(|&ip| (ip, builder.create_block()))
        .collect();
    let after_debit: BTreeMap<usize, Block> = publication_sources
        .iter()
        .filter(|ip| source_debit(&instructions[local_by_ip[ip]]) != 0)
        .map(|&ip| (ip, builder.create_block()))
        .collect();
    let variables = Variables {
        // Two-argument non-tail recursion can preserve an opaque second
        // argument in Y0. External returns and nil also need tagged transport.
        tagged_words,
        x: std::array::from_fn(|_| builder.declare_var(I64)),
        used_x: std::array::from_fn(|index| {
            sites
                .values()
                .any(|site| site.initialized.contains(Register::X(index as u16)))
        }),
        y: std::array::from_fn(|_| builder.declare_var(I64)),
        reductions: builder.declare_var(I64),
        parent_count: builder.declare_var(I64),
        scalar_entries: Default::default(),
    };
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let p = builder.block_params(entry);
    let [
        x,
        y,
        parents,
        capacity,
        metadata,
        reductions,
        observed,
        interrupt,
        selector,
        parent_count,
    ] = [p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9]];
    let contexts = [p[10], p[11], p[12]];
    let inputs = Inputs {
        runtime_context: contexts[0],
        code_context: contexts[1],
        frame_context: contexts[2],
        x,
        y,
        parents,
        capacity,
        metadata,
        observed,
        interrupt,
    };
    builder.def_var(variables.reductions, reductions);
    builder.def_var(variables.parent_count, parent_count);
    variables
        .scalar_entries
        .borrow_mut()
        .insert(entry, [reductions, parent_count]);
    let zero = builder.ins().iconst(
        I64,
        if variables.tagged_words {
            NIL_WORD as i64
        } else {
            0
        },
    );
    for variable in variables.x {
        builder.def_var(variable, zero);
    }
    for variable in variables.y {
        builder.def_var(variable, zero);
    }
    let capacity_valid = builder.ins().icmp_imm(
        IntCC::UnsignedLessThanOrEqual,
        capacity,
        MAX_CONTINUATION_RECORDS,
    );
    let count_valid = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, parent_count, capacity);
    let valid = builder.ins().band(capacity_valid, count_valid);
    let entry_dispatch = builder.create_block();
    builder.ins().brif(valid, entry_dispatch, &[], refused, &[]);
    switch_to_block(&mut builder, entry_dispatch, &variables);
    let is_fresh = builder.ins().icmp_imm(IntCC::Equal, selector, 0);
    builder
        .ins()
        .brif(is_fresh, fresh, &[], resume_dispatch, &[]);

    switch_to_block(&mut builder, fresh, &variables);
    let no_parents = builder.ins().icmp_imm(IntCC::Equal, parent_count, 0);
    let fresh_load = builder.create_block();
    builder
        .ins()
        .brif(no_parents, fresh_load, &[], refused, &[]);
    switch_to_block(&mut builder, fresh_load, &variables);
    let mut canonical_inputs = {
        let mut inputs = Vec::new();
        inputs
            .try_reserve_exact(publication_sources.len() + 1)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        inputs
    };
    let fresh_failure = if !tagged_words {
        let deopt = builder.create_block();
        builder.set_cold_block(deopt);
        let mut loads = Vec::new();
        loads
            .try_reserve_exact(head.arity as usize)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        canonical_inputs.push(IntegerBodyCanonicalInput {
            source: sites[&entry_ip].source,
            input_block: fresh_load,
            loads,
            deopt,
        });
        deopt
    } else {
        refused
    };
    for index in 0..head.arity {
        let _load = load_current_word(
            &mut builder,
            &variables,
            Register::X(index as u16),
            inputs,
            fresh_failure,
        )?;
        if !tagged_words {
            canonical_inputs.last_mut().unwrap().loads.push(_load);
        }
    }
    builder.ins().jump(
        *blocks
            .get(&entry_ip)
            .ok_or(RecursiveCallPublicationError::Semantic)?,
        &[],
    );

    switch_to_block(&mut builder, resume_dispatch, &variables);
    for (&ip, &block) in &reload_blocks {
        let next = builder.create_block();
        let matches = builder
            .ins()
            .icmp_imm(IntCC::Equal, selector, selector_for(ip)?);
        builder.ins().brif(matches, block, &[], next, &[]);
        switch_to_block(&mut builder, next, &variables);
    }
    builder.ins().jump(refused, &[]);
    let mut publications = Vec::new();
    publications
        .try_reserve_exact(publication_sources.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for (&ip, &block) in &reload_blocks {
        switch_to_block(&mut builder, block, &variables);
        let site = sites[&ip];
        let values = published_values(site);
        let reload_failure = if !tagged_words && !values.is_empty() {
            let deopt = builder.create_block();
            builder.set_cold_block(deopt);
            canonical_inputs.push(IntegerBodyCanonicalInput {
                source: site.source,
                input_block: block,
                loads: Vec::new(),
                deopt,
            });
            deopt
        } else {
            refused
        };
        let mut reload = Vec::new();
        let mut reload_loads = Vec::new();
        reload_loads
            .try_reserve_exact(values.len())
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        reload
            .try_reserve_exact(values.len())
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        for value in &values {
            let StatepointValue::TermRegister(register) = value.value else {
                unreachable!()
            };
            reload_loads.push(load_current_word(
                &mut builder,
                &variables,
                register,
                inputs,
                reload_failure,
            )?);
            reload.push(register);
        }
        if !tagged_words && !values.is_empty() {
            let loads = &mut canonical_inputs.last_mut().unwrap().loads;
            loads
                .try_reserve_exact(reload_loads.len())
                .map_err(|_| RecursiveCallPublicationError::Storage)?;
            loads.extend(reload_loads.iter().copied());
        }
        // The linked child returns through this same canonical reload arm.
        // Its actual budget, like X0 and the retained Y words, comes from the
        // bank just published by the synchronous child-return boundary.
        let reload_reductions = {
            let remaining = builder.ins().load(
                I64,
                MemFlagsData::new(),
                inputs.metadata,
                METADATA_REDUCTIONS,
            );
            builder.def_var(variables.reductions, remaining);
            builder.func.dfg.value_def(remaining).unwrap_inst()
        };
        let reload_parent_count = {
            let count = builder.ins().load(
                I64,
                MemFlagsData::new(),
                inputs.metadata,
                METADATA_PARENT_COUNT,
            );
            builder.def_var(variables.parent_count, count);
            builder.func.dfg.value_def(count).unwrap_inst()
        };
        let resume_target = after_debit.get(&ip).copied().unwrap_or(blocks[&ip]);
        let reload_branch = builder.ins().jump(resume_target, &[]);
        publications.push(IntegerBodyPublication {
            source: site.source,
            resume: StaticResumePoint::Site(InstructionSite::instruction(site.source)),
            values,
            reload,
            reload_block: block,
            reload_loads,
            reload_reductions,
            reload_parent_count,
            reload_branch,
            resume_target,
            reduction: match source_debit(&instructions[local_by_ip[&ip]]) {
                0 => StatepointReductionRule::NoAdditionalCharge,
                cost => StatepointReductionRule::ExactBefore(cost),
            },
            interrupt: matches!(
                instructions[local_by_ip[&ip]],
                Instruction::Call { .. } | Instruction::CallOnly { .. } | Instruction::Return
            )
            .then_some(StatepointInterruptRule::PollBefore),
        });
    }
    let mut debits = Vec::new();
    let mut parent_facts = Vec::new();
    let mut parent_restores = Vec::new();
    let mut parent_dispatches = Vec::new();
    let mut emitted_exits = Vec::new();
    parent_facts
        .try_reserve_exact(parent_actions.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    let machine_site = {
        let mut external = instructions
            .iter()
            .zip(source_ips)
            .filter(|(instruction, _)| {
                matches!(
                    instruction,
                    Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
                )
            });
        match (external.next(), external.next()) {
            (Some((Instruction::CallExt { arity: 1..=2, .. }, ip)), None) => Some(*ip),
            _ => None,
        }
    };
    for (&ip, &block) in &blocks {
        switch_to_block(&mut builder, block, &variables);
        #[cfg(feature = "repeated-pure-forwarding-jit")]
        if forwarding_successors.contains(&ip) {
            // Capture the source block's SSA entry before this instruction
            // writes any register. Every X variable has a canonical entry
            // definition, including slots unused by the source IR.
            source_x_entries.insert(
                ip,
                std::array::from_fn(|index| builder.use_var(variables.x[index])),
            );
        }
        let local = local_by_ip[&ip];
        let instruction = &instructions[local];
        let site = sites[&ip];
        let next_ip = ip
            .checked_add(1)
            .ok_or(RecursiveCallPublicationError::Offset)?;
        let next = blocks.get(&next_ip).copied();
        if external_successors.contains(&ip) {
            // A real interrupt publication also certifies the successor bank
            // that ordinary cross-module Return restores for native reentry.
            poll(&mut builder, site, &variables, inputs, &mut pending_exits)?;
        }
        match instruction {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::TestHeap { .. } => {
                jump_next(&mut builder, next)?;
            }
            Instruction::IsInteger { src, .. } => {
                if variables.tagged_words {
                    small_operand(&mut builder, &variables, src, site, &mut pending_exits)?;
                }
                jump_next(&mut builder, next)?;
            }
            Instruction::Allocate { .. } | Instruction::AllocateHeap { .. } => {
                let zero = builder.ins().iconst(
                    I64,
                    if variables.tagged_words {
                        NIL_WORD as i64
                    } else {
                        0
                    },
                );
                for variable in variables.y {
                    builder.def_var(variable, zero);
                }
                jump_next(&mut builder, next)?;
            }
            Instruction::Deallocate { .. } => jump_next(&mut builder, next)?,
            Instruction::Move { src, dst } => {
                if matches!(src, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
                {
                    let deopt = exit_block(
                        &mut builder,
                        site,
                        IntegerBodyExit::Deopt,
                        &mut pending_exits,
                    )?;
                    builder.ins().jump(deopt, &[]);
                    continue;
                }
                let value = operand(&mut builder, &variables, src)?;
                builder.def_var(register_variable(&variables, *dst)?, value);
                jump_next(&mut builder, next)?;
            }
            Instruction::Swap { a, b } => {
                let a = register_variable(&variables, *a)?;
                let b = register_variable(&variables, *b)?;
                let original_a = builder.use_var(a);
                let original_b = builder.use_var(b);
                builder.def_var(a, original_b);
                builder.def_var(b, original_a);
                jump_next(&mut builder, next)?;
            }
            Instruction::IsEqExact { fail, a, b }
            | Instruction::IsGe { fail, a, b }
            | Instruction::IsLt { fail, a, b } => {
                let a = small_operand(&mut builder, &variables, a, site, &mut pending_exits)?;
                let b = small_operand(&mut builder, &variables, b, site, &mut pending_exits)?;
                let condition = match instruction {
                    Instruction::IsEqExact { .. } => IntCC::Equal,
                    Instruction::IsGe { .. } => IntCC::SignedGreaterThanOrEqual,
                    _ => IntCC::SignedLessThan,
                };
                let succeeds = builder.ins().icmp(condition, a, b);
                let failure = target_or_deopt(
                    &mut builder,
                    *fail,
                    &label_ips,
                    &blocks,
                    site,
                    &mut pending_exits,
                )?;
                builder.ins().brif(
                    succeeds,
                    next.ok_or(RecursiveCallPublicationError::Semantic)?,
                    &[],
                    failure,
                    &[],
                );
            }
            Instruction::SelectVal { src, fail, cases } => {
                let value = small_operand(&mut builder, &variables, src, site, &mut pending_exits)?;
                for (case, target) in cases {
                    let target = target_or_deopt(
                        &mut builder,
                        *target,
                        &label_ips,
                        &blocks,
                        site,
                        &mut pending_exits,
                    )?;
                    let next_case = builder.create_block();
                    let matches = builder.ins().icmp_imm(
                        IntCC::Equal,
                        value,
                        case.as_small()
                            .ok_or(RecursiveCallPublicationError::UnsupportedIntegerBody)?,
                    );
                    builder.ins().brif(matches, target, &[], next_case, &[]);
                    switch_to_block(&mut builder, next_case, &variables);
                }
                let failure = target_or_deopt(
                    &mut builder,
                    *fail,
                    &label_ips,
                    &blocks,
                    site,
                    &mut pending_exits,
                )?;
                builder.ins().jump(failure, &[]);
            }
            Instruction::GcBif2 { bif, a, b, dst, .. }
            | Instruction::Bif2 { bif, a, b, dst, .. } => {
                use crate::compiler::InspectionIntegerOpcode as Op;
                let op = match crate::compiler::inspection_integer_opcode(bif_table, *bif) {
                    Some(op @ (Op::Add | Op::Sub | Op::Mul | Op::Band | Op::Bor | Op::Bxor)) => op,
                    _ => return Err(RecursiveCallPublicationError::UnsupportedIntegerBody),
                };
                let (check_lower, check_upper) = if matches!(op, Op::Band | Op::Bor | Op::Bxor) {
                    (false, false)
                } else if matches!(op, Op::Mul) {
                    (true, true)
                } else {
                    constant_arithmetic_checks(a, b, matches!(op, Op::Sub))
                };
                let a = small_operand(&mut builder, &variables, a, site, &mut pending_exits)?;
                let b = small_operand(&mut builder, &variables, b, site, &mut pending_exits)?;
                let value = match op {
                    Op::Sub => builder.ins().isub(a, b),
                    Op::Add => builder.ins().iadd(a, b),
                    Op::Mul => {
                        // A low-half product is faithful only when the high
                        // half is its sign extension. Refuse before writing
                        // the destination; bytecode retains both operands.
                        let value = builder.ins().imul(a, b);
                        let high = builder.ins().smulhi(a, b);
                        let sign = builder.ins().sshr_imm(value, 63);
                        let fits = builder.ins().icmp(IntCC::Equal, high, sign);
                        let accepted = builder.create_block();
                        let deopt = exit_block(
                            &mut builder,
                            site,
                            IntegerBodyExit::Deopt,
                            &mut pending_exits,
                        )?;
                        builder.ins().brif(fits, accepted, &[], deopt, &[]);
                        switch_to_block(&mut builder, accepted, &variables);
                        value
                    }
                    Op::Band => builder.ins().band(a, b),
                    Op::Bor => builder.ins().bor(a, b),
                    Op::Bxor => builder.ins().bxor(a, b),
                    _ => unreachable!(),
                };
                // The faithful arithmetic result must also fit the canonical
                // Small range; a wider product belongs to ordinary bytecode.
                let fits = match (check_lower, check_upper) {
                    (true, true) => {
                        // Wrapping translation maps exactly [MIN, MAX] to
                        // [0, MAX - MIN]. Every other i64 bit pattern maps
                        // outside that unsigned interval, including values
                        // whose translation crosses the signed i64 boundary.
                        let biased = builder.ins().iadd_imm(value, -FIXNUM_MIN);
                        builder.ins().icmp_imm(
                            IntCC::UnsignedLessThanOrEqual,
                            biased,
                            FIXNUM_MAX - FIXNUM_MIN,
                        )
                    }
                    (true, false) => {
                        builder
                            .ins()
                            .icmp_imm(IntCC::SignedGreaterThanOrEqual, value, FIXNUM_MIN)
                    }
                    (false, true) => {
                        builder
                            .ins()
                            .icmp_imm(IntCC::SignedLessThanOrEqual, value, FIXNUM_MAX)
                    }
                    (false, false) => builder.ins().iconst(I8, 1),
                };
                let accepted = builder.create_block();
                let deopt = exit_block(
                    &mut builder,
                    site,
                    IntegerBodyExit::Deopt,
                    &mut pending_exits,
                )?;
                builder.ins().brif(fits, accepted, &[], deopt, &[]);
                switch_to_block(&mut builder, accepted, &variables);
                let word = if variables.tagged_words {
                    tag_small(&mut builder, value)
                } else {
                    value
                };
                builder.def_var(register_variable(&variables, *dst)?, word);
                jump_next(&mut builder, next)?;
            }
            Instruction::BsStartMatch3 { .. }
            | Instruction::BsStartMatch4 { .. }
            | Instruction::BsMatch { .. } => {
                let handoff = exit_block(
                    &mut builder,
                    site,
                    IntegerBodyExit::Deopt,
                    &mut pending_exits,
                )?;
                builder.ins().jump(handoff, &[]);
            }
            Instruction::CallExt { .. } | Instruction::CallExtOnly { .. } => {
                #[cfg(feature = "repeated-pure-forwarding-jit")]
                if let Some((_, successor_ip)) = forwarding_sites.get(&ip).copied()
                    && let Instruction::CallExt { arity: 2, .. } = instruction
                    && variables.tagged_words
                    && successor_ip == next_ip
                {
                    let successor = sites
                        .get(&successor_ip)
                        .copied()
                        .ok_or(RecursiveCallPublicationError::Semantic)?;
                    let forwarding = emit_argument_forwarding(
                        &mut builder,
                        site,
                        successor,
                        next.ok_or(RecursiveCallPublicationError::Semantic)?,
                        inputs,
                        &variables,
                        &mut pending_exits,
                        site.live_x_after,
                    )?;
                    forwardings
                        .try_reserve(1)
                        .map_err(|_| RecursiveCallPublicationError::Storage)?;
                    forwardings.push(forwarding);
                    continue;
                }
                if machine_site == Some(ip)
                    && let Instruction::CallExt { arity, .. } = instruction
                {
                    machine_child::emit(
                        &mut builder,
                        site,
                        sites[&next_ip],
                        *arity,
                        *reload_blocks
                            .get(&next_ip)
                            .ok_or(RecursiveCallPublicationError::Semantic)?,
                        &variables,
                        inputs,
                        &mut pending_exits,
                    )?;
                    continue;
                }
                // The original call has not executed. Its dispatcher selects
                // descriptor/saved-call entry cost before its own yield poll.
                let handoff = exit_block(
                    &mut builder,
                    site,
                    IntegerBodyExit::Deopt,
                    &mut pending_exits,
                )?;
                builder.ins().jump(handoff, &[]);
            }
            Instruction::Call { arity, label } | Instruction::CallOnly { arity, label } => {
                let cost = StandardCost::cost(instruction);
                let debit = charge(&mut builder, &variables, instruction)
                    .ok_or(RecursiveCallPublicationError::Semantic)?;
                let after = *after_debit
                    .get(&ip)
                    .ok_or(RecursiveCallPublicationError::Semantic)?;
                debits
                    .try_reserve(1)
                    .map_err(|_| RecursiveCallPublicationError::Storage)?;
                debits.push(IntegerBodyDebit {
                    source: site.source,
                    amount: cost,
                    instruction: debit,
                    after_debit: after,
                });
                builder.ins().jump(after, &[]);
                switch_to_block(&mut builder, after, &variables);
                poll(&mut builder, site, &variables, inputs, &mut pending_exits)?;
                if matches!(instruction, Instruction::Call { .. }) {
                    if site.y_words != 1 || !site.initialized.contains(Register::Y(0)) {
                        return Err(RecursiveCallPublicationError::UninitializedWord);
                    }
                    let count = builder.use_var(variables.parent_count);
                    let fits = builder
                        .ins()
                        .icmp(IntCC::UnsignedLessThan, count, inputs.capacity);
                    let accepted = builder.create_block();
                    let capacity_exit = exit_block(
                        &mut builder,
                        site,
                        IntegerBodyExit::Deopt,
                        &mut pending_exits,
                    )?;
                    builder.ins().brif(fits, accepted, &[], capacity_exit, &[]);
                    switch_to_block(&mut builder, accepted, &variables);
                    let address = record_address(&mut builder, inputs.parents, count);
                    let saved_word = builder.use_var(variables.y[0]);
                    let saved = if variables.tagged_words {
                        saved_word
                    } else {
                        tag_small(&mut builder, saved_word)
                    };
                    let term_store = builder.ins().store(MemFlagsData::new(), saved, address, 0);
                    let action = parent_actions
                        .get(&ip)
                        .ok_or(RecursiveCallPublicationError::Semantic)?;
                    let target = action
                        .target
                        .ok_or(RecursiveCallPublicationError::Semantic)?;
                    if target.offset().index() != next_ip {
                        return Err(RecursiveCallPublicationError::Semantic);
                    }
                    let coordinate = builder.ins().iconst(I64, selector_for(next_ip)?);
                    let coordinate_store =
                        builder
                            .ins()
                            .store(MemFlagsData::new(), coordinate, address, 8);
                    let count = builder.ins().iadd_imm(count, 1);
                    builder.def_var(variables.parent_count, count);
                    let count_update = builder.func.dfg.value_def(count).unwrap_inst();
                    parent_facts
                        .try_reserve(1)
                        .map_err(|_| RecursiveCallPublicationError::Storage)?;
                    parent_facts.push(IntegerBodyParent {
                        action: action.clone(),
                        saved_y: Register::Y(0),
                        record_words: 2,
                        push_block: builder.current_block().expect("parent push block"),
                        term_store,
                        saved_word: saved,
                        coordinate_store,
                        count_update,
                        continuation_block: *blocks
                            .get(&next_ip)
                            .ok_or(RecursiveCallPublicationError::Semantic)?,
                    });
                } else if site.y_words != 0 {
                    return Err(RecursiveCallPublicationError::TailFrame);
                }
                let zero = builder.ins().iconst(
                    I64,
                    if variables.tagged_words {
                        NIL_WORD as i64
                    } else {
                        0
                    },
                );
                for variable in variables.x.iter().skip(*arity as usize) {
                    builder.def_var(*variable, zero);
                }
                let destination = label_ips
                    .get(label)
                    .and_then(|ip| blocks.get(ip))
                    .copied()
                    .ok_or(RecursiveCallPublicationError::NonmemberCall)?;
                builder.ins().jump(destination, &[]);
            }
            Instruction::Return => {
                let cost = StandardCost::cost(instruction);
                let debit = charge(&mut builder, &variables, instruction)
                    .ok_or(RecursiveCallPublicationError::Semantic)?;
                let after = *after_debit
                    .get(&ip)
                    .ok_or(RecursiveCallPublicationError::Semantic)?;
                debits
                    .try_reserve(1)
                    .map_err(|_| RecursiveCallPublicationError::Storage)?;
                debits.push(IntegerBodyDebit {
                    source: site.source,
                    amount: cost,
                    instruction: debit,
                    after_debit: after,
                });
                builder.ins().jump(after, &[]);
                switch_to_block(&mut builder, after, &variables);
                poll(&mut builder, site, &variables, inputs, &mut pending_exits)?;
                let count = builder.use_var(variables.parent_count);
                let has_parent = builder.ins().icmp_imm(IntCC::NotEqual, count, 0);
                let restore = builder.create_block();
                let done = builder.create_block();
                builder.ins().brif(has_parent, restore, &[], done, &[]);
                switch_to_block(&mut builder, done, &variables);
                let (term_stores, _normalization_stores, scalar_stores) = publish(
                    &mut builder,
                    site,
                    &variables,
                    inputs,
                    PublishedWords::Variables,
                )?;
                emitted_exits
                    .try_reserve(1)
                    .map_err(|_| RecursiveCallPublicationError::Storage)?;
                emitted_exits.push(IntegerBodyEmittedExit {
                    source: site.source,
                    block: done,
                    exit: IntegerBodyExit::Return,
                    reload_block: None,
                    term_stores,
                    normalization_stores: _normalization_stores,
                    scalar_stores,
                });
                let status = builder.ins().iconst(I32, IntegerBodyExit::Return as i64);
                builder.ins().return_(&[status]);
                switch_to_block(&mut builder, restore, &variables);
                let count = builder.ins().iadd_imm(count, -1);
                let address = record_address(&mut builder, inputs.parents, count);
                let saved = builder.ins().load(I64, MemFlagsData::new(), address, 0);
                let term_load = builder.func.dfg.value_def(saved).unwrap_inst();
                let coordinate = builder.ins().load(I64, MemFlagsData::new(), address, 8);
                let coordinate_load = builder.func.dfg.value_def(coordinate).unwrap_inst();
                let restore_block = builder.current_block().expect("parent restore block");
                builder.def_var(variables.parent_count, count);
                let saved = if variables.tagged_words {
                    saved
                } else {
                    // This body's parent stores encode Small words. Native
                    // reentry preserves that prefix; bytecode ancestors are
                    // outside this invocation's parent bank.
                    builder.ins().sshr_imm(saved, i64::from(TAG_SHIFT))
                };
                builder.def_var(variables.y[0], saved);
                let zero = builder.ins().iconst(
                    I64,
                    if variables.tagged_words {
                        NIL_WORD as i64
                    } else {
                        0
                    },
                );
                for variable in variables.x.iter().skip(1) {
                    builder.def_var(*variable, zero);
                }
                let dispatch_branch = builder.ins().jump(return_dispatch, &[coordinate.into()]);
                parent_restores
                    .try_reserve(1)
                    .map_err(|_| RecursiveCallPublicationError::Storage)?;
                parent_restores.push(IntegerBodyParentRestore {
                    source: site.source,
                    block: restore_block,
                    term_load,
                    coordinate_load,
                    dispatch_branch,
                });
            }
            Instruction::Jump { label } => {
                let destination = label_ips
                    .get(label)
                    .and_then(|ip| blocks.get(ip))
                    .copied()
                    .ok_or(RecursiveCallPublicationError::Semantic)?;
                builder.ins().jump(destination, &[]);
            }
            _ => return Err(RecursiveCallPublicationError::UnsupportedIntegerBody),
        }
    }
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    for forwarding in &mut forwardings {
        forwarding.successor_x = *source_x_entries
            .get(&forwarding.successor.offset.index())
            .ok_or(RecursiveCallPublicationError::Semantic)?;
    }
    switch_to_block(&mut builder, return_dispatch, &variables);
    let coordinate = builder.block_params(return_dispatch)[0];
    for action in parent_actions.values() {
        let target = action
            .target
            .ok_or(RecursiveCallPublicationError::Semantic)?;
        let target_ip = target.offset().index();
        let next = builder.create_block();
        let matches = builder
            .ins()
            .icmp_imm(IntCC::Equal, coordinate, selector_for(target_ip)?);
        let target_block = *blocks
            .get(&target_ip)
            .ok_or(RecursiveCallPublicationError::Semantic)?;
        let branch = builder.ins().brif(matches, target_block, &[], next, &[]);
        parent_dispatches
            .try_reserve(1)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        parent_dispatches.push(IntegerBodyParentDispatch {
            action: action.clone(),
            branch,
            target_block,
        });
        switch_to_block(&mut builder, next, &variables);
    }
    builder.ins().jump(defensive_refused, &[]);
    let defensive_refusal = {
        switch_to_block(&mut builder, defensive_refused, &variables);
        let remaining = builder.use_var(variables.reductions);
        let count = builder.use_var(variables.parent_count);
        let marker = builder.ins().iconst(I64, -1);
        let scalar_stores = [
            (remaining, METADATA_REDUCTIONS),
            (observed, METADATA_INTERRUPT),
            (marker, METADATA_SOURCE),
            (count, METADATA_PARENT_COUNT),
        ]
        .map(|(value, offset)| {
            (
                offset,
                builder
                    .ins()
                    .store(MemFlagsData::new(), value, metadata, offset),
            )
        });
        let status = builder.ins().iconst(I32, IntegerBodyExit::Refused as i64);
        builder.ins().return_(&[status]);
        IntegerBodyRefusal {
            block: defensive_refused,
            scalar_stores,
        }
    };
    switch_to_block(&mut builder, refused, &variables);
    // Refusal does not overwrite input words. Its scalar receipt cannot stand
    // in for reconstruction of an activation or a runtime lifetime authority.
    let (remaining, count) = (reductions, parent_count);
    let refusal_fields = [
        (remaining, METADATA_REDUCTIONS),
        (inputs.observed, METADATA_INTERRUPT),
        (selector, METADATA_SOURCE),
        (count, METADATA_PARENT_COUNT),
    ];
    let refusal_stores = refusal_fields.map(|(value, offset)| {
        let store = builder
            .ins()
            .store(MemFlagsData::new(), value, inputs.metadata, offset);
        (offset, store)
    });
    let status = builder.ins().iconst(I32, IntegerBodyExit::Refused as i64);
    builder.ins().return_(&[status]);
    for (block, site, exit) in pending_exits {
        switch_to_block(&mut builder, block, &variables);
        let (term_stores, _normalization_stores, scalar_stores) = publish(
            &mut builder,
            site,
            &variables,
            inputs,
            PublishedWords::Variables,
        )?;
        emitted_exits
            .try_reserve(1)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        emitted_exits.push(IntegerBodyEmittedExit {
            source: site.source,
            block,
            exit,
            reload_block: Some(
                *reload_blocks
                    .get(&site.source.offset.index())
                    .ok_or(RecursiveCallPublicationError::Semantic)?,
            ),
            term_stores,
            normalization_stores: _normalization_stores,
            scalar_stores,
        });
        let status = builder.ins().iconst(I32, exit as i64);
        builder.ins().return_(&[status]);
    }
    for input in &canonical_inputs {
        switch_to_block(&mut builder, input.deopt, &variables);
        let site = sites[&input.source.offset.index()];
        let (term_stores, normalization_stores, scalar_stores) = publish(
            &mut builder,
            site,
            &variables,
            inputs,
            PublishedWords::CanonicalBank,
        )?;
        emitted_exits
            .try_reserve(1)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        emitted_exits.push(IntegerBodyEmittedExit {
            source: site.source,
            block: input.deopt,
            exit: IntegerBodyExit::Deopt,
            reload_block: Some(reload_blocks[&input.source.offset.index()]),
            term_stores,
            normalization_stores,
            scalar_stores,
        });
        let status = builder.ins().iconst(I32, IntegerBodyExit::Deopt as i64);
        builder.ins().return_(&[status]);
    }
    builder.seal_all_blocks();
    builder.finalize();
    let draft = IntegerBodyDraft {
        context,
        publications,
        parents: parent_facts,
        parent_restores,
        parent_dispatches,
        exits: emitted_exits,
        execution: executions,
        initialization: initializations,
        debits,
        #[cfg(feature = "repeated-pure-forwarding-jit")]
        forwardings,
        defensive_refusal,
        refusal: IntegerBodyRefusal {
            block: refused,
            scalar_stores: refusal_stores,
        },
        parent_record_bytes: CONTINUATION_RECORD_BYTES,
        max_parent_records: MAX_CONTINUATION_RECORDS,
        running_x_words: INTEGER_RUNNING_X_WORDS as u32,
        current_y_words: INTEGER_CURRENT_Y_WORDS as u32,
        scalar_entries: variables.scalar_entries.into_inner(),
        #[cfg(feature = "repeated-pure-forwarding-jit")]
        source_blocks: blocks,
        canonical_inputs,
    };
    draft
        .before_instruction_schema()
        .map_err(|error| match error {
            IntegerRecursionBeforeInstructionRejection::Allocation => {
                RecursiveCallPublicationError::Storage
            }
            _ => RecursiveCallPublicationError::Semantic,
        })?;
    Ok(draft)
}

fn integer_constant(function: &cranelift_codegen::ir::Function, value: Value) -> Option<u64> {
    let ValueDef::Result(inst, _) = function.dfg.value_def(value) else {
        return None;
    };
    match function.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits() as u64),
        _ => None,
    }
}

fn selector_for(ip: usize) -> Result<i64, RecursiveCallPublicationError> {
    ip.checked_add(1)
        .and_then(|selector| i64::try_from(selector).ok())
        .ok_or(RecursiveCallPublicationError::Offset)
}

pub(crate) fn validate_integer_instruction(
    instruction: &Instruction,
    bif_table: &BifTable,
) -> Result<(), RecursiveCallPublicationError> {
    let supported = match instruction {
        Instruction::Label { .. }
        | Instruction::Line { .. }
        | Instruction::DebugLine { .. }
        | Instruction::Return
        | Instruction::Jump { .. }
        | Instruction::TestHeap { .. } => true,
        Instruction::Move { src, dst } => valid_word_operand(src) && valid_register(*dst),
        Instruction::BsStartMatch3 {
            src: Operand::Register(Register::X(src)),
            dst: Register::X(dst),
            ..
        }
        | Instruction::BsStartMatch4 {
            src: Operand::Register(Register::X(src)),
            dst: Register::X(dst),
            ..
        } => {
            usize::from(*src) < INTEGER_RUNNING_X_WORDS
                && usize::from(*dst) < INTEGER_RUNNING_X_WORDS
        }
        Instruction::BsMatch {
            ctx: Operand::Register(Register::X(index)),
            commands,
            ..
        } => {
            usize::from(*index) < INTEGER_RUNNING_X_WORDS
                && commands.iter().all(|command| match command {
                    dreamvm_ir::BsMatchCommand::Integer {
                        dst: Register::X(index),
                        flags,
                        size,
                        unit,
                        ..
                    } => {
                        usize::from(*index) < INTEGER_RUNNING_X_WORDS
                            && !flags.signed
                            && !flags.little
                            && !flags.native
                            && size
                                .checked_mul(u64::from(*unit))
                                .is_some_and(|bits| bits <= 60)
                    }
                    dreamvm_ir::BsMatchCommand::NeverMatches
                    | dreamvm_ir::BsMatchCommand::EnsureAtLeast { .. }
                    | dreamvm_ir::BsMatchCommand::EnsureExactly { .. }
                    | dreamvm_ir::BsMatchCommand::Eq { .. }
                    | dreamvm_ir::BsMatchCommand::Skip { .. } => true,
                    _ => false,
                })
        }
        Instruction::Swap { a, b } => valid_register(*a) && valid_register(*b),
        Instruction::Allocate { stack_need, .. } | Instruction::AllocateHeap { stack_need, .. } => {
            usize::from(*stack_need) <= INTEGER_CURRENT_Y_WORDS
        }
        Instruction::Deallocate { n } => usize::from(*n) <= INTEGER_CURRENT_Y_WORDS,
        Instruction::Call { arity, .. } | Instruction::CallOnly { arity, .. } => {
            (1..=2).contains(arity)
        }
        Instruction::CallExt { arity, .. } | Instruction::CallExtOnly { arity, .. } => {
            (0..=3).contains(arity)
        }
        Instruction::IsInteger { src, .. } => valid_operand(src),
        Instruction::IsEqExact { a, b, .. }
        | Instruction::IsGe { a, b, .. }
        | Instruction::IsLt { a, b, .. } => valid_operand(a) && valid_operand(b),
        Instruction::GcBif2 { bif, a, b, dst, .. } | Instruction::Bif2 { bif, a, b, dst, .. } => {
            valid_operand(a)
                && valid_operand(b)
                && valid_register(*dst)
                && matches!(
                    crate::compiler::inspection_integer_opcode(bif_table, *bif),
                    Some(
                        crate::compiler::InspectionIntegerOpcode::Add
                            | crate::compiler::InspectionIntegerOpcode::Sub
                            | crate::compiler::InspectionIntegerOpcode::Mul
                            | crate::compiler::InspectionIntegerOpcode::Band
                            | crate::compiler::InspectionIntegerOpcode::Bor
                            | crate::compiler::InspectionIntegerOpcode::Bxor
                    )
                )
                && (!matches!(
                    crate::compiler::inspection_integer_opcode(bif_table, *bif),
                    Some(
                        crate::compiler::InspectionIntegerOpcode::Band
                            | crate::compiler::InspectionIntegerOpcode::Bor
                            | crate::compiler::InspectionIntegerOpcode::Bxor
                    )
                ) || bif_table.selected_small_arithmetic_operator(*bif).is_some())
        }
        Instruction::SelectVal { src, cases, .. } => {
            valid_operand(src)
                && cases.iter().all(|(value, _)| {
                    value
                        .as_small()
                        .is_some_and(|value| (FIXNUM_MIN..=FIXNUM_MAX).contains(&value))
                })
        }
        _ => false,
    };
    if supported {
        Ok(())
    } else {
        Err(RecursiveCallPublicationError::UnsupportedIntegerBody)
    }
}

// Each register already holds a qualified i60 scalar. Exact admitted literals
// narrow only this operation's mathematical range; no facts cross CFG edges.
fn constant_arithmetic_checks(a: &Operand, b: &Operand, subtract: bool) -> (bool, bool) {
    let bounds = |operand: &Operand| match operand {
        Operand::Literal(value) => {
            let value = value
                .as_small()
                .expect("admitted arithmetic literal is small");
            (i128::from(value), i128::from(value))
        }
        Operand::Register(_) => (i128::from(FIXNUM_MIN), i128::from(FIXNUM_MAX)),
    };
    let (a_min, a_max) = bounds(a);
    let (b_min, b_max) = bounds(b);
    let (minimum, maximum) = if subtract {
        (a_min - b_max, a_max - b_min)
    } else {
        (a_min + b_min, a_max + b_max)
    };
    (
        minimum < i128::from(FIXNUM_MIN),
        maximum > i128::from(FIXNUM_MAX),
    )
}

fn valid_register(register: Register) -> bool {
    matches!(register, Register::X(index) if usize::from(index) < INTEGER_RUNNING_X_WORDS)
        || matches!(register, Register::Y(index) if usize::from(index) < INTEGER_CURRENT_Y_WORDS)
}
fn valid_word_operand(operand: &Operand) -> bool {
    valid_operand(operand)
        || matches!(operand, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Nil | dreamvm_ir::ModuleValue::Atom(_)))
}

fn valid_operand(operand: &Operand) -> bool {
    match operand {
        Operand::Register(register) => valid_register(*register),
        Operand::Literal(value) => value
            .as_small()
            .is_some_and(|value| (FIXNUM_MIN..=FIXNUM_MAX).contains(&value)),
    }
}

fn register_variable(
    variables: &Variables,
    register: Register,
) -> Result<Variable, RecursiveCallPublicationError> {
    match register {
        Register::X(index) if usize::from(index) < INTEGER_RUNNING_X_WORDS => {
            Ok(variables.x[index as usize])
        }
        Register::Y(index) if usize::from(index) < INTEGER_CURRENT_Y_WORDS => {
            Ok(variables.y[index as usize])
        }
        _ => Err(RecursiveCallPublicationError::UnsupportedIntegerBody),
    }
}

fn operand(
    builder: &mut FunctionBuilder<'_>,
    variables: &Variables,
    operand: &Operand,
) -> Result<Value, RecursiveCallPublicationError> {
    Ok(match operand {
        Operand::Register(register) => builder.use_var(register_variable(variables, *register)?),
        Operand::Literal(value) => {
            if !variables.tagged_words {
                return Ok(builder.ins().iconst(
                    I64,
                    value
                        .as_small()
                        .ok_or(RecursiveCallPublicationError::UnsupportedIntegerBody)?,
                ));
            }
            let bits = match value.as_ref() {
                dreamvm_ir::ModuleValue::Nil => NIL_WORD,
                _ => {
                    let value = value
                        .as_small()
                        .ok_or(RecursiveCallPublicationError::UnsupportedIntegerBody)?;
                    dreamvm_term::execution_word_proof().execution_bits(
                        dreamvm_term::execution_word_proof()
                            .small(value)
                            .map_err(|_| RecursiveCallPublicationError::UnsupportedIntegerBody)?,
                    )
                }
            };
            builder.ins().iconst(I64, bits as i64)
        }
    })
}

fn small_operand(
    builder: &mut FunctionBuilder<'_>,
    variables: &Variables,
    source: &Operand,
    site: Site,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
) -> Result<Value, RecursiveCallPublicationError> {
    let word = operand(builder, variables, source)?;
    if !variables.tagged_words {
        return Ok(word);
    }
    if let Operand::Literal(value) = source {
        return Ok(builder.ins().iconst(
            I64,
            value
                .as_small()
                .ok_or(RecursiveCallPublicationError::UnsupportedIntegerBody)?,
        ));
    }
    let tag = builder.ins().band_imm(word, TAG_MASK as i64);
    let small = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
    let accepted = builder.create_block();
    let deopt = exit_block(builder, site, IntegerBodyExit::Deopt, pending)?;
    builder.ins().brif(small, accepted, &[], deopt, &[]);
    switch_to_block(builder, accepted, variables);
    Ok(builder.ins().sshr_imm(word, i64::from(TAG_SHIFT)))
}

fn tag_small(builder: &mut FunctionBuilder<'_>, value: Value) -> Value {
    let shifted = builder.ins().ishl_imm(value, i64::from(TAG_SHIFT));
    builder.ins().bor_imm(shifted, SMALL_TAG as i64)
}

fn load_current_word(
    builder: &mut FunctionBuilder<'_>,
    variables: &Variables,
    register: Register,
    inputs: Inputs,
    refused: Block,
) -> Result<Inst, RecursiveCallPublicationError> {
    let (base, offset) = match register {
        Register::X(index) if usize::from(index) < INTEGER_RUNNING_X_WORDS => {
            (inputs.x, i32::from(index) * 8)
        }
        Register::Y(index) if usize::from(index) < INTEGER_CURRENT_Y_WORDS => {
            (inputs.y, i32::from(index) * 8)
        }
        _ => return Err(RecursiveCallPublicationError::UnsupportedIntegerBody),
    };
    let word = builder.ins().load(I64, MemFlagsData::new(), base, offset);
    let load = builder.func.dfg.value_def(word).unwrap_inst();
    let value = if variables.tagged_words {
        word
    } else {
        let tag = builder.ins().band_imm(word, TAG_MASK as i64);
        let small = builder.ins().icmp_imm(IntCC::Equal, tag, SMALL_TAG as i64);
        let accepted = builder.create_block();
        builder.ins().brif(small, accepted, &[], refused, &[]);
        switch_to_block(builder, accepted, variables);
        builder.ins().sshr_imm(word, i64::from(TAG_SHIFT))
    };
    builder.def_var(register_variable(variables, register)?, value);
    Ok(load)
}

fn published_values(site: Site) -> Vec<StatepointValueLocation> {
    (0..INTEGER_RUNNING_X_WORDS)
        .map(|index| Register::X(index as u16))
        .chain((0..INTEGER_CURRENT_Y_WORDS).map(|index| Register::Y(index as u16)))
        .filter(|register| {
            site.initialized.contains(*register)
                && (!matches!(register, Register::Y(index) if *index >= site.y_words))
        })
        .map(|register| StatepointValueLocation {
            value: StatepointValue::TermRegister(register),
            location: match register {
                Register::X(index) => StatepointLocation::RunningXBank { index },
                Register::Y(index) => StatepointLocation::ActivationWordSpill {
                    word: u32::from(index),
                    representation: StatepointValueRepresentation::TermWord,
                    mutability: StatepointLocationMutability::Writable,
                },
            },
        })
        .collect()
}

type NormalizationStores = Vec<(Register, Inst)>;

#[derive(Clone, Copy)]
enum PublishedWords {
    Variables,
    CanonicalBank,
}

#[allow(
    clippy::type_complexity,
    reason = "return the actual term stores and fixed scalar stores used by independent verification"
)]
fn publish(
    builder: &mut FunctionBuilder<'_>,
    site: Site,
    variables: &Variables,
    inputs: Inputs,
    words: PublishedWords,
) -> Result<
    (
        Vec<(StatepointValueLocation, Inst, Value)>,
        NormalizationStores,
        [(i32, Inst); 4],
    ),
    RecursiveCallPublicationError,
> {
    let mut term_stores = Vec::new();
    term_stores
        .try_reserve_exact(INTEGER_RUNNING_X_WORDS + INTEGER_CURRENT_Y_WORDS)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for value in published_values(site) {
        let StatepointValue::TermRegister(register) = value.value else {
            unreachable!()
        };
        let (base, offset) = match register {
            Register::X(index) => (inputs.x, i32::from(index) * 8),
            Register::Y(index) => (inputs.y, i32::from(index) * 8),
        };
        let word = match words {
            PublishedWords::Variables => {
                let scalar = builder.use_var(register_variable(variables, register)?);
                if variables.tagged_words {
                    scalar
                } else {
                    tag_small(builder, scalar)
                }
            }
            PublishedWords::CanonicalBank => {
                builder.ins().load(I64, MemFlagsData::new(), base, offset)
            }
        };
        let store = builder.ins().store(MemFlagsData::new(), word, base, offset);
        term_stores.push((value, store, word));
    }
    let mut normalization_stores = {
        let mut stores = Vec::new();
        stores
            .try_reserve_exact(INTEGER_RUNNING_X_WORDS + INTEGER_CURRENT_Y_WORDS)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        stores
    };
    // Dead X cells become canonical nil; an uninitialized active Y cell stays
    // explicitly NonValue and is absent from the emitted term inventory.
    for index in 0..INTEGER_RUNNING_X_WORDS as u16 {
        if variables.used_x[index as usize] && !site.initialized.contains(Register::X(index)) {
            let nil = builder.ins().iconst(I64, NIL_WORD as i64);
            let _store =
                builder
                    .ins()
                    .store(MemFlagsData::new(), nil, inputs.x, i32::from(index) * 8);
            normalization_stores.push((Register::X(index), _store));
        }
    }
    for index in 0..site.y_words {
        if !site.initialized.contains(Register::Y(index)) {
            let proof = dreamvm_term::execution_word_proof();
            let non_value = builder
                .ins()
                .iconst(I64, proof.execution_bits(proof.non_value()) as i64);
            let _store = builder.ins().store(
                MemFlagsData::new(),
                non_value,
                inputs.y,
                i32::from(index) * 8,
            );
            normalization_stores.push((Register::Y(index), _store));
        }
    }
    let remaining = builder.use_var(variables.reductions);
    let count = builder.use_var(variables.parent_count);
    let source = builder
        .ins()
        .iconst(I64, selector_for(site.source.offset.index())?);
    let fields = [
        (remaining, METADATA_REDUCTIONS),
        (inputs.observed, METADATA_INTERRUPT),
        (source, METADATA_SOURCE),
        (count, METADATA_PARENT_COUNT),
    ];
    let scalar_stores = fields.map(|(value, offset)| {
        let store = builder
            .ins()
            .store(MemFlagsData::new(), value, inputs.metadata, offset);
        (offset, store)
    });
    Ok((term_stores, normalization_stores, scalar_stores))
}

fn exit_block(
    builder: &mut FunctionBuilder<'_>,
    site: Site,
    exit: IntegerBodyExit,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
) -> Result<Block, RecursiveCallPublicationError> {
    pending
        .try_reserve(1)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    let stopped = builder.create_block();
    builder.set_cold_block(stopped);
    pending.push((stopped, site, exit));
    Ok(stopped)
}

fn target_or_deopt(
    builder: &mut FunctionBuilder<'_>,
    label: Label,
    labels: &BTreeMap<Label, usize>,
    blocks: &BTreeMap<usize, Block>,
    site: Site,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
) -> Result<Block, RecursiveCallPublicationError> {
    if let Some(block) = labels.get(&label).and_then(|ip| blocks.get(ip)) {
        return Ok(*block);
    }
    exit_block(builder, site, IntegerBodyExit::Deopt, pending)
}

fn poll(
    builder: &mut FunctionBuilder<'_>,
    site: Site,
    variables: &Variables,
    inputs: Inputs,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
) -> Result<(), RecursiveCallPublicationError> {
    let remaining = builder.use_var(variables.reductions);
    let exhausted = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThanOrEqual, remaining, 0);
    let current = builder
        .ins()
        .atomic_load(I64, MemFlagsData::new(), inputs.interrupt);
    let interrupted = builder
        .ins()
        .icmp(IntCC::NotEqual, current, inputs.observed);
    let after_interrupt = builder.create_block();
    let interrupt_exit = exit_block(builder, site, IntegerBodyExit::Interrupt, pending)?;
    builder
        .ins()
        .brif(interrupted, interrupt_exit, &[], after_interrupt, &[]);
    switch_to_block(builder, after_interrupt, variables);
    let accepted = builder.create_block();
    let yield_exit = exit_block(builder, site, IntegerBodyExit::Yield, pending)?;
    builder
        .ins()
        .brif(exhausted, yield_exit, &[], accepted, &[]);
    switch_to_block(builder, accepted, variables);
    Ok(())
}

// Every cycle in the admitted semantic CFG must cross an actual generated
// call/return poll. Removing those nodes must leave a DAG. This proof uses
// qualified outcome targets, including branch forms with indirect label maps.
fn reject_unpolled_cycles(
    module: &DreamModule,
    execution: &[CompilerExecutionIr],
    sites: &BTreeMap<usize, Site>,
) -> Result<(), RecursiveCallPublicationError> {
    let mut vertices = Vec::new();
    vertices
        .try_reserve_exact(sites.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for &ip in sites.keys() {
        if !matches!(
            module.instructions[ip],
            Instruction::Call { .. } | Instruction::CallOnly { .. } | Instruction::Return
        ) {
            vertices.push(ip);
        }
    }
    let mut indegree = Vec::new();
    indegree
        .try_reserve_exact(vertices.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    indegree.resize(vertices.len(), 0usize);
    let mut edges = Vec::new();
    for ir in execution {
        for node in ir.instructions() {
            let Ok(from) = vertices.binary_search(&node.source.offset.index()) else {
                continue;
            };
            for action in node.actions() {
                let Some(target) = action.target else {
                    continue;
                };
                let Ok(to) = vertices.binary_search(&target.offset().index()) else {
                    continue;
                };
                edges
                    .try_reserve(1)
                    .map_err(|_| RecursiveCallPublicationError::Storage)?;
                edges.push((from, to));
                indegree[to] = indegree[to]
                    .checked_add(1)
                    .ok_or(RecursiveCallPublicationError::ProofLimit)?;
            }
        }
    }
    let mut ready = Vec::new();
    ready
        .try_reserve_exact(vertices.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    ready.extend(
        indegree
            .iter()
            .enumerate()
            .filter_map(|(index, count)| (*count == 0).then_some(index)),
    );
    edges.sort_unstable();
    let mut visited = 0;
    while let Some(from) = ready.pop() {
        visited += 1;
        let first = edges.partition_point(|(source, _)| *source < from);
        for &(_, to) in edges[first..]
            .iter()
            .take_while(|(source, _)| *source == from)
        {
            indegree[to] -= 1;
            if indegree[to] == 0 {
                ready.push(to);
            }
        }
    }
    if visited == vertices.len() {
        Ok(())
    } else {
        Err(RecursiveCallPublicationError::UnsupportedIntegerBody)
    }
}

// External calls leave native execution before admission. Their actual entry
// policy belongs to the original dispatcher, not the scalar body's cost map.
fn source_debit(instruction: &Instruction) -> u32 {
    if matches!(
        instruction,
        Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
    ) {
        0
    } else {
        StandardCost::cost(instruction)
    }
}

#[cfg(feature = "repeated-pure-forwarding-jit")]
fn emit_argument_forwarding(
    builder: &mut FunctionBuilder<'_>,
    site: Site,
    successor: Site,
    successor_block: Block,
    inputs: Inputs,
    variables: &Variables,
    pending: &mut Vec<(Block, Site, IntegerBodyExit)>,
    live_x_after: u8,
) -> Result<IntegerBodyForwarding, RecursiveCallPublicationError> {
    use crate::execution_word_lowering::entry_adapter::ArgumentForwardingTarget as Target;
    use crate::execution_word_lowering::entry_adapter::CodePrefix;

    let fallback = exit_block(builder, site, IntegerBodyExit::Deopt, pending)?;
    let target_address = builder.ins().load(
        I64,
        MemFlagsData::new(),
        inputs.code_context,
        core::mem::offset_of!(CodePrefix, forwarding_target) as i32,
    );
    let target_load = builder.func.dfg.value_def(target_address).unwrap_inst();
    let target_present = builder.ins().icmp_imm(IntCC::NotEqual, target_address, 0);
    let target_block = builder.create_block();
    let target_guard = builder
        .ins()
        .brif(target_present, target_block, &[], fallback, &[]);
    switch_to_block(builder, target_block, variables);

    let mut field_loads = Vec::new();
    field_loads
        .try_reserve_exact(11)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    let active = load_forwarding_field(
        builder,
        target_address,
        core::mem::offset_of!(Target<'static>, valid),
        &mut field_loads,
    );
    let active = builder.ins().icmp_imm(IntCC::Equal, active, 1);
    let active_block = builder.create_block();
    let active_guard = builder.ins().brif(active, active_block, &[], fallback, &[]);
    switch_to_block(builder, active_block, variables);

    let load_field =
        |builder: &mut FunctionBuilder<'_>, offset: usize, field_loads: &mut Vec<(usize, Inst)>| {
            load_forwarding_field(builder, target_address, offset, field_loads)
        };
    let source = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, source),
        &mut field_loads,
    );
    let after = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, successor),
        &mut field_loads,
    );
    let argument0 = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, arguments),
        &mut field_loads,
    );
    let argument1 = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, arguments) + 8,
        &mut field_loads,
    );
    let ordinal = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, ordinal),
        &mut field_loads,
    );
    let debit_value = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, debit),
        &mut field_loads,
    );
    let callable_epoch = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, callable_epoch),
        &mut field_loads,
    );
    let trace_pointer = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, trace_generation),
        &mut field_loads,
    );
    let expected_trace_generation = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, expected_trace_generation),
        &mut field_loads,
    );
    let debugger_pointer = load_field(
        builder,
        core::mem::offset_of!(Target<'static>, debugger_attached),
        &mut field_loads,
    );

    let trace_present = builder.ins().icmp_imm(IntCC::NotEqual, trace_pointer, 0);
    let debugger_present = builder.ins().icmp_imm(IntCC::NotEqual, debugger_pointer, 0);
    let observer_pointers = builder.ins().band(trace_present, debugger_present);
    let observer_block = builder.create_block();
    let observer_guard = builder
        .ins()
        .brif(observer_pointers, observer_block, &[], fallback, &[]);
    switch_to_block(builder, observer_block, variables);

    let trace_generation = builder
        .ins()
        .atomic_load(I64, MemFlagsData::new(), trace_pointer);
    let trace_load = builder.func.dfg.value_def(trace_generation).unwrap_inst();
    let debugger_attached = builder
        .ins()
        .atomic_load(I8, MemFlagsData::new(), debugger_pointer);
    let debugger_load = builder.func.dfg.value_def(debugger_attached).unwrap_inst();
    let current_epoch = builder
        .ins()
        .atomic_load(I64, MemFlagsData::new(), inputs.interrupt);
    let epoch_load = builder.func.dfg.value_def(current_epoch).unwrap_inst();

    let arguments = [
        builder.use_var(variables.x[0]),
        builder.use_var(variables.x[1]),
    ];
    let mut checks = Vec::new();
    checks
        .try_reserve_exact(13)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    checks.push(builder.ins().icmp_imm(
        IntCC::Equal,
        source,
        selector_for(site.source.offset.index())? as i64,
    ));
    checks.push(builder.ins().icmp_imm(
        IntCC::Equal,
        after,
        selector_for(successor.source.offset.index())? as i64,
    ));
    checks.push(builder.ins().icmp(IntCC::Equal, argument0, arguments[0]));
    checks.push(builder.ins().icmp(IntCC::Equal, argument1, arguments[1]));
    checks.push(builder.ins().icmp_imm(IntCC::UnsignedLessThan, ordinal, 2));
    checks.push(
        builder
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, debit_value, 0),
    );
    checks.push(builder.ins().icmp_imm(
        IntCC::UnsignedLessThanOrEqual,
        debit_value,
        i64::from(i32::MAX),
    ));
    checks.push(
        builder
            .ins()
            .icmp(IntCC::Equal, callable_epoch, inputs.observed),
    );
    checks.push(
        builder
            .ins()
            .icmp(IntCC::Equal, current_epoch, callable_epoch),
    );
    checks.push(
        builder
            .ins()
            .icmp(IntCC::Equal, trace_generation, expected_trace_generation),
    );
    checks.push(builder.ins().icmp_imm(IntCC::Equal, debugger_attached, 0));
    let remaining = builder.use_var(variables.reductions);
    checks.push(
        builder
            .ins()
            .icmp(IntCC::SignedGreaterThan, remaining, debit_value),
    );
    let mut guard = checks[0];
    for check in checks.iter().copied().skip(1) {
        guard = builder.ins().band(guard, check);
    }
    let accepted = builder.create_block();
    let guard_branch = builder.ins().brif(guard, accepted, &[], fallback, &[]);
    switch_to_block(builder, accepted, variables);

    let debit = builder.ins().isub(remaining, debit_value);
    builder.def_var(variables.reductions, debit);
    let first_argument = builder.ins().icmp_imm(IntCC::Equal, ordinal, 0);
    let selected = builder
        .ins()
        .select(first_argument, arguments[0], arguments[1]);
    builder.def_var(variables.x[0], selected);
    let nil = builder.ins().iconst(I64, NIL_WORD as i64);
    let mut dead_x_values = Vec::new();
    dead_x_values
        .try_reserve_exact(INTEGER_RUNNING_X_WORDS - 1)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for (index, variable) in variables.x.iter().enumerate().skip(1) {
        if live_x_after & (1u8 << index) == 0 {
            builder.def_var(*variable, nil);
            dead_x_values.push(builder.use_var(*variable));
        }
    }
    // Keep a valid edge snapshot until the successor's normal source visit
    // supplies its actual SSA block entry.
    let successor_x = std::array::from_fn(|index| builder.use_var(variables.x[index]));
    builder.ins().jump(successor_block, &[]);

    Ok(IntegerBodyForwarding {
        source: site.source,
        successor: successor.source,
        target_load,
        target: target_address,
        target_guard,
        active_guard,
        field_loads,
        checks,
        trace_load,
        debugger_load,
        epoch_load,
        observer_guard,
        debit: builder.func.dfg.value_def(debit).unwrap_inst(),
        debit_value,
        guard,
        guard_branch,
        accepted,
        fallback,
        arguments,
        selected,
        result: selected,
        live_x_after,
        dead_x_values,
        successor_x,
        successor_block,
    })
}

#[cfg(feature = "repeated-pure-forwarding-jit")]
fn load_forwarding_field(
    builder: &mut FunctionBuilder<'_>,
    target: Value,
    offset: usize,
    loads: &mut Vec<(usize, Inst)>,
) -> Value {
    let value = builder
        .ins()
        .load(I64, MemFlagsData::new(), target, offset as i32);
    let instruction = builder.func.dfg.value_def(value).unwrap_inst();
    loads.push((offset, instruction));
    value
}

fn charge(
    builder: &mut FunctionBuilder<'_>,
    variables: &Variables,
    instruction: &Instruction,
) -> Option<Inst> {
    let cost = StandardCost::cost(instruction);
    if cost == 0 {
        return None;
    }
    let remaining = builder.use_var(variables.reductions);
    let remaining = builder.ins().iadd_imm(remaining, -i64::from(cost));
    let debit = builder.func.dfg.value_def(remaining).unwrap_inst();
    builder.def_var(variables.reductions, remaining);
    Some(debit)
}

fn record_address(builder: &mut FunctionBuilder<'_>, base: Value, count: Value) -> Value {
    let offset = builder.ins().imul_imm(count, CONTINUATION_RECORD_BYTES);
    builder.ins().iadd(base, offset)
}

fn jump_next(
    builder: &mut FunctionBuilder<'_>,
    next: Option<Block>,
) -> Result<(), RecursiveCallPublicationError> {
    builder
        .ins()
        .jump(next.ok_or(RecursiveCallPublicationError::Semantic)?, &[]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::ir::Opcode;
    use cranelift_codegen::settings;
    use cranelift_module::{Linkage, Module, default_libcall_names};
    use cranelift_object::{ObjectBuilder, ObjectModule};
    use dreamvm_ir::lower;
    use dreamvm_loader::parse_beam;

    #[test]
    fn unsigned_small_interval_preserves_signed_and_wrapping_boundaries() {
        let check = |value: i64| {
            let translated = value.wrapping_sub(FIXNUM_MIN) as u64;
            assert_eq!(
                translated <= (FIXNUM_MAX - FIXNUM_MIN) as u64,
                (FIXNUM_MIN..=FIXNUM_MAX).contains(&value),
                "interval membership for {value}"
            );
        };
        // Exercise both acceptance endpoints, the full i64 extremes and the
        // signed wrap in the biased value, not only reachable small sums.
        for value in [i64::MIN, i64::MAX, FIXNUM_MIN, FIXNUM_MAX, 0] {
            for delta in -2..=2 {
                check(value.wrapping_add(delta));
            }
        }
        for bit in 0..63 {
            let power = 1_i64 << bit;
            for value in [power, -power] {
                for delta in -2..=2 {
                    check(value.wrapping_add(delta));
                }
            }
        }
    }

    #[test]
    fn constant_arithmetic_preserves_required_signed_boundary_checks() {
        let register = Operand::Register(Register::X(0));
        let literal = |value| Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small(value)));
        assert_eq!(
            constant_arithmetic_checks(&register, &register, false),
            (true, true)
        );
        assert_eq!(
            constant_arithmetic_checks(&register, &register, true),
            (true, true)
        );
        for value in [FIXNUM_MIN, -1, 0, 1, FIXNUM_MAX] {
            for subtract in [false, true] {
                for reverse in [false, true] {
                    let constant = literal(value);
                    let (a, b) = if reverse {
                        (&constant, &register)
                    } else {
                        (&register, &constant)
                    };
                    let (lower, upper) = constant_arithmetic_checks(a, b, subtract);
                    for operand in [FIXNUM_MIN, -1, 0, 1, FIXNUM_MAX] {
                        let (a, b) = if reverse {
                            (value, operand)
                        } else {
                            (operand, value)
                        };
                        let result = if subtract {
                            i128::from(a) - i128::from(b)
                        } else {
                            i128::from(a) + i128::from(b)
                        };
                        assert!(lower || result >= i128::from(FIXNUM_MIN));
                        assert!(upper || result <= i128::from(FIXNUM_MAX));
                    }
                }
            }
        }
        assert_eq!(
            constant_arithmetic_checks(&register, &literal(1), false),
            (false, true)
        );
        assert_eq!(
            constant_arithmetic_checks(&register, &literal(1), true),
            (true, false)
        );
        assert_eq!(
            constant_arithmetic_checks(&register, &literal(-1), false),
            (true, false)
        );
        assert_eq!(
            constant_arithmetic_checks(&register, &literal(-1), true),
            (false, true)
        );
        assert_eq!(
            constant_arithmetic_checks(&register, &literal(0), false),
            (false, false)
        );
    }

    #[test]
    fn real_fib_completed_return_seal_rejects_wrong_source_store() {
        let mut body = draft("fib", "fib");
        body.before_instruction_schema()
            .expect("real return receipts qualify");
        let returned = body
            .exits
            .iter()
            .find(|exit| exit.exit == IntegerBodyExit::Return)
            .expect("real fib has a completed return");
        let source_store = returned
            .scalar_stores
            .iter()
            .find(|(offset, _)| *offset == METADATA_SOURCE)
            .expect("actual source store")
            .1;
        let InstructionData::Store { offset, .. } = &mut body.context.func.dfg.insts[source_store]
        else {
            panic!("emitter records an actual store");
        };
        *offset = METADATA_PARENT_COUNT.into();
        assert!(matches!(
            body.before_instruction_schema(),
            Err(IntegerRecursionBeforeInstructionRejection::Publication)
        ));
    }

    fn draft(fixture: &str, head: &str) -> IntegerBodyDraft {
        let bif_table = BifTable::new();
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("committed real BEAM fixture");
        let module = lower(&representation, &bif_table).expect("real fixture lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == head)
            })
            .expect("canonical selected function");
        crate::compiler::lower_execution_word_integer_body(
            &module,
            function,
            &bif_table,
            CallConv::SystemV,
        )
        .expect("actual selected integer SCC body lowers")
    }

    #[test]
    fn real_external_call_deopts_keep_the_original_entry_unpaid() {
        for (fixture, head) in [
            ("jit_callext_a", "run"),
            ("jit_callext_native_a", "hot"),
            ("dream_reduction_model_probe", "pdkeys1"),
            ("jit_retained_recursive", "hold"),
            ("jit_retained_recursive", "hold_zero"),
        ] {
            let body = draft(fixture, head);
            let bifs = BifTable::new();
            let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture)).unwrap();
            let module = lower(&repr, &bifs).unwrap();
            let schema = body.before_instruction_schema().unwrap();
            let mut external = 0;
            for publication in &body.publications {
                if !matches!(
                    module.instructions.get(publication.source.offset.index()),
                    Some(Instruction::CallExt { .. } | Instruction::CallExtOnly { .. })
                ) {
                    continue;
                }
                external += 1;
                assert_eq!(
                    publication.reduction,
                    StatepointReductionRule::NoAdditionalCharge
                );
                assert!(
                    !body
                        .debits
                        .iter()
                        .any(|debit| debit.source == publication.source)
                );
                let site = schema
                    .verify_current_frame(
                        publication.source,
                        INTEGER_RUNNING_X_WORDS,
                        INTEGER_CURRENT_Y_WORDS,
                    )
                    .unwrap();
                assert_eq!(site.debit().paid_reductions(), None);
                assert!(
                    body.exits
                        .iter()
                        .any(|exit| exit.source == publication.source
                            && exit.exit == IntegerBodyExit::Deopt)
                );
            }
            assert!(
                external > 0,
                "real external source retained for {fixture}:{head}"
            );
        }
    }

    #[test]
    fn real_fib_body_emits_parents_polls_publication_and_reload() {
        let draft = draft("fib", "fib");
        let flags = settings::Flags::new(settings::builder());
        cranelift_codegen::verify_function(&draft.context.func, &flags)
            .expect("actual body CLIF independently verifies");
        assert!(!draft.parents.is_empty());
        assert!(draft.parents.iter().all(|parent| {
            matches!(parent.action.kind, ControlFlowEdgeKind::CallReturn { .. })
                && parent.action.target.is_some()
                && parent.record_words == 2
                && parent.saved_y == Register::Y(0)
        }));
        assert!(!draft.publications.is_empty());
        for publication in &draft.publications {
            assert_eq!(
                publication.resume,
                StaticResumePoint::Site(InstructionSite::instruction(publication.source))
            );
            assert!(matches!(
                publication.reduction,
                StatepointReductionRule::NoAdditionalCharge
                    | StatepointReductionRule::ExactBefore(_)
            ));
            let published: Vec<_> = publication
                .values
                .iter()
                .map(|value| {
                    let StatepointValue::TermRegister(register) = value.value else {
                        panic!("body only stores register terms");
                    };
                    register
                })
                .collect();
            assert_eq!(publication.reload, published);
        }
        let opcodes: Vec<_> = draft
            .context
            .func
            .layout
            .blocks()
            .flat_map(|block| draft.context.func.layout.block_insts(block))
            .map(|instruction| draft.context.func.dfg.insts[instruction].opcode())
            .collect();
        assert!(opcodes.contains(&Opcode::AtomicLoad));
        assert!(opcodes.contains(&Opcode::Iadd));
        assert!(opcodes.contains(&Opcode::Isub));
        assert!(!opcodes.contains(&Opcode::Call));
        assert_eq!(draft.running_x_words, INTEGER_RUNNING_X_WORDS as u32);
        assert_eq!(draft.current_y_words, INTEGER_CURRENT_Y_WORDS as u32);
    }

    #[test]
    fn real_fib_exit_and_parent_facts_name_actual_emission() {
        let draft = draft("fib", "fib");
        let function = &draft.context.func;
        let mut exit_blocks = BTreeSet::new();
        for exit in &draft.exits {
            assert!(exit_blocks.insert(exit.block));
            let node = draft
                .semantic_site(exit.source)
                .expect("exact retained semantic source");
            let publication = draft
                .publications
                .iter()
                .find(|site| site.source == node.source)
                .expect("source has a generated reload inventory");
            let stored: Vec<_> = exit
                .term_stores
                .iter()
                .map(|(value, _, _)| *value)
                .collect();
            assert_eq!(stored, publication.values);
            assert_eq!(
                exit.scalar_stores.map(|(offset, _)| offset),
                [
                    METADATA_REDUCTIONS,
                    METADATA_INTERRUPT,
                    METADATA_SOURCE,
                    METADATA_PARENT_COUNT
                ]
            );
            for inst in exit
                .term_stores
                .iter()
                .map(|(_, inst, _)| inst)
                .chain(exit.scalar_stores.iter().map(|(_, inst)| inst))
            {
                assert_eq!(function.dfg.insts[*inst].opcode(), Opcode::Store);
                assert_eq!(function.layout.inst_block(*inst), Some(exit.block));
            }
            if exit.exit == IntegerBodyExit::Return {
                assert_eq!(exit.reload_block, None);
            } else {
                assert_eq!(exit.reload_block, Some(publication.reload_block));
            }
        }
        exit_blocks.insert(draft.refusal.block);
        exit_blocks.insert(draft.defensive_refusal.block);
        for block in function.layout.blocks() {
            if function
                .layout
                .block_insts(block)
                .any(|inst| function.dfg.insts[inst].opcode() == Opcode::Return)
            {
                assert!(
                    exit_blocks.contains(&block),
                    "every actual return has an emitted exit fact"
                );
            }
        }
        for publication in &draft.publications {
            assert_eq!(publication.reload.len(), publication.reload_loads.len());
            for inst in &publication.reload_loads {
                assert_eq!(function.dfg.insts[*inst].opcode(), Opcode::Load);
            }
        }
        for parent in &draft.parents {
            assert!(
                draft
                    .semantic_site(parent.action.source.source())
                    .expect("exact parent semantic source")
                    .actions()
                    .contains(&parent.action)
            );
            assert_eq!(
                function.layout.inst_block(parent.term_store),
                Some(parent.push_block)
            );
            assert_eq!(
                function.layout.inst_block(parent.coordinate_store),
                Some(parent.push_block)
            );
            for inst in [parent.term_store, parent.coordinate_store] {
                assert_eq!(function.dfg.insts[inst].opcode(), Opcode::Store);
            }
        }
        assert_eq!(draft.parent_dispatches.len(), draft.parents.len());
        for parent in &draft.parents {
            let dispatch = draft
                .parent_dispatches
                .iter()
                .find(|dispatch| dispatch.action == parent.action)
                .expect("stored coordinate has exact emitted semantic dispatch");
            assert_eq!(dispatch.target_block, parent.continuation_block);
            assert_eq!(function.dfg.insts[dispatch.branch].opcode(), Opcode::Brif);
        }
        assert!(!draft.parent_restores.is_empty());
        for restore in &draft.parent_restores {
            for inst in [restore.term_load, restore.coordinate_load] {
                assert_eq!(function.dfg.insts[inst].opcode(), Opcode::Load);
                assert_eq!(function.layout.inst_block(inst), Some(restore.block));
            }
        }
        assert_eq!(draft.parent_record_bytes, 16);
    }

    #[test]
    fn real_fib_parent_schema_independently_checks_runtime_records() {
        let draft = draft("fib", "fib");
        let schema = draft.parent_schema().expect("actual emitted parent schema");
        schema
            .bind(&draft.execution)
            .expect("exact complete IR binding");
        let coordinate =
            selector_for(draft.parents[0].action.target.unwrap().offset().index()).unwrap() as u64;
        // The schema checks ordinals and coordinates, not term ownership. A
        // later term-root loan must qualify each selected execution word.
        let words = [0, coordinate, 0, coordinate, 0, u64::MAX];
        let records = schema
            .verify_records(&words, 2, 3)
            .expect("exact active prefix");
        assert_eq!(records.term_word_ordinals().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(records.actions().count(), 2);
        assert!(matches!(
            schema.verify_records(&words, 3, 3),
            Err(IntegerRecursionParentRejection::Coordinate)
        ));
        assert!(matches!(
            schema.verify_records(&words, 4, 3),
            Err(IntegerRecursionParentRejection::Extent)
        ));
        assert!(matches!(
            schema.verify_records(&words[..4], 2, 3),
            Err(IntegerRecursionParentRejection::Extent)
        ));
    }

    #[test]
    fn real_fib_parent_certificate_rejects_changed_actual_store() {
        let mut draft = draft("fib", "fib");
        let store = draft.parents[0].coordinate_store;
        let InstructionData::Store { offset, .. } = &mut draft.context.func.dfg.insts[store] else {
            panic!("actual parent store");
        };
        *offset = 0.into();
        assert!(matches!(
            draft.parent_schema(),
            Err(IntegerRecursionParentRejection::Layout)
        ));
    }

    #[test]
    fn real_fib_parent_certificate_rejects_missing_emitted_action() {
        let mut draft = draft("fib", "fib");
        draft.parents.pop();
        assert!(matches!(
            draft.parent_schema(),
            Err(IntegerRecursionParentRejection::ActionInventory)
        ));
    }

    #[test]
    fn real_fib_parent_schema_rejects_duplicate_offset_and_wrong_arity() {
        let mut draft = draft("fib", "fib");
        draft.execution.push(draft.execution[0].clone());
        assert!(matches!(
            draft.parent_schema(),
            Err(IntegerRecursionParentRejection::Binding)
        ));
        draft.execution.pop();
        draft.execution[0].function.arity = 2;
        assert!(matches!(
            draft.parent_schema(),
            Err(IntegerRecursionParentRejection::Semantic)
        ));
    }

    #[test]
    fn real_fib_before_instruction_schema_preserves_paid_resume_and_roots() {
        let draft = draft("fib", "fib");
        let schema = draft
            .before_instruction_schema()
            .expect("actual cold current/parent certificate");
        schema
            .bind(&draft.execution)
            .expect("exact semantic binding");
        for exit in draft
            .exits
            .iter()
            .filter(|exit| exit.exit != IntegerBodyExit::Return)
        {
            let site = schema
                .verify_current_frame(
                    exit.source,
                    INTEGER_RUNNING_X_WORDS,
                    INTEGER_CURRENT_Y_WORDS,
                )
                .expect("actual source and bank extents");
            let publication = draft
                .publications
                .iter()
                .find(|publication| publication.source == exit.source)
                .unwrap();
            assert_eq!(site.roots(), publication.values);
            assert_eq!(site.debit().source(), exit.source);
            if let Some(debit) = draft
                .debits
                .iter()
                .find(|debit| debit.source == exit.source)
            {
                assert_eq!(site.debit().paid_reductions(), Some(debit.amount));
                assert_eq!(publication.resume_target, debit.after_debit);
                assert_ne!(
                    draft.context.func.layout.inst_block(debit.instruction),
                    Some(debit.after_debit)
                );
            } else {
                assert_eq!(site.debit().paid_reductions(), None);
            }
        }
        assert!(matches!(
            schema.verify_current_frame(draft.exits[0].source, 1, 1),
            Err(IntegerRecursionBeforeInstructionRejection::Extent)
        ));
    }

    #[test]
    fn real_fib_before_instruction_schema_rejects_changed_actual_debit() {
        let mut draft = draft("fib", "fib");
        draft.debits[0].amount += 1;
        assert!(matches!(
            draft.before_instruction_schema(),
            Err(IntegerRecursionBeforeInstructionRejection::Phase)
        ));
    }

    #[test]
    fn real_fib_before_instruction_schema_rejects_changed_actual_current_store() {
        let mut draft = draft("fib", "fib");
        let store = draft
            .exits
            .iter()
            .find(|exit| exit.exit != IntegerBodyExit::Return)
            .unwrap()
            .term_stores[0]
            .1;
        let InstructionData::Store { offset, .. } = &mut draft.context.func.dfg.insts[store] else {
            panic!("actual current store");
        };
        *offset = 8.into();
        assert!(matches!(
            draft.before_instruction_schema(),
            Err(IntegerRecursionBeforeInstructionRejection::Publication)
        ));
    }

    #[test]
    fn real_fib_owned_statepoints_survive_context_drop_and_repeat_exactly() {
        let (context, packet) = draft("fib", "fib")
            .into_context_and_statepoints()
            .expect("actual receipts seal before codegen");
        drop(context);
        let (_, repeat) = draft("fib", "fib")
            .into_context_and_statepoints()
            .expect("independent same-source load seals");
        assert_eq!(packet.fingerprint(), repeat.fingerprint());
        packet
            .bind(repeat.execution())
            .expect("complete same-source IR binds");
        assert!(!packet.sites().is_empty());
        assert!(!packet.parent_directory().is_empty());
        let (_, tail) = draft("jit_tailchain", "ping")
            .into_context_and_statepoints()
            .expect("real tail body seals");
        assert_ne!(packet.fingerprint(), tail.fingerprint());
    }

    #[test]
    fn real_fib_owned_statepoints_refuse_ir_changed_after_sealing() {
        let draft = draft("fib", "fib");
        let ownership = draft
            .before_instruction_schema()
            .expect("real emitted proof")
            .seal_ownership()
            .expect("canonical source seal");
        let mut execution = draft.execution;
        execution[0].function.arity += 1;
        assert!(matches!(
            ownership.attach_execution(execution),
            Err(IntegerRecursionBeforeInstructionRejection::Binding)
        ));
    }

    #[test]
    fn actual_fib_function_body_emits_machine_object() {
        let isa = cranelift_native::builder()
            .expect("supported host ISA")
            .finish(settings::Flags::new(settings::builder()))
            .expect("host ISA");
        let call_conv = isa.default_call_conv();
        let mut draft = draft("fib", "fib");
        draft.context.func.signature.call_conv = call_conv;
        let backend = ObjectBuilder::new(isa, "word_integer_fib", default_libcall_names())
            .expect("object backend");
        let mut object = ObjectModule::new(backend);
        let function = object
            .declare_function(
                "word_integer_fib_body",
                Linkage::Local,
                &draft.context.func.signature,
            )
            .expect("actual body declaration");
        let mut adapter = super::super::entry_adapter::emit_integer_entry_adapter(
            &mut object,
            function,
            "word_integer_fib",
        )
        .expect("actual three-context entry adapter");
        assert_eq!(adapter.context.func.signature.params.len(), 3);
        assert_eq!(
            adapter.context.func.dfg.inst_args(adapter.body_call).len(),
            super::super::entry_adapter::INTEGER_BODY_ARGUMENTS
        );
        for argument in adapter
            .context
            .func
            .dfg
            .inst_args(adapter.body_call)
            .iter()
            .take(10)
        {
            let ValueDef::Result(instruction, _) = adapter.context.func.dfg.value_def(*argument)
            else {
                panic!("each body argument is loaded from its actual context field");
            };
            assert!(matches!(
                adapter.context.func.dfg.insts[instruction],
                InstructionData::Load { .. }
            ));
        }
        let (mut context, statepoints) = draft
            .into_context_and_statepoints()
            .expect("seal exact statepoints before codegen mutates instruction IDs");
        let fingerprint = statepoints.fingerprint();
        object
            .define_function(function, &mut context)
            .expect("actual body machine lowering");
        object
            .define_function(adapter.function, &mut adapter.context)
            .expect("actual entry machine lowering");
        let bytes = object.finish().emit().expect("actual body object emission");
        assert!(!bytes.is_empty());
        assert_eq!(statepoints.fingerprint(), fingerprint);
    }

    #[test]
    fn real_tail_body_has_no_native_parent_pushes() {
        let draft = draft("jit_tailchain", "ping");
        let flags = settings::Flags::new(settings::builder());
        cranelift_codegen::verify_function(&draft.context.func, &flags)
            .expect("tail body verifies");
        assert!(draft.parents.is_empty());
        assert!(
            draft
                .publications
                .iter()
                .any(|site| site.interrupt == Some(StatepointInterruptRule::PollBefore))
        );
        assert!(draft.publications.iter().all(|site| {
            site.values
                .iter()
                .all(|value| !matches!(value.value, StatepointValue::TermRegister(Register::Y(_))))
        }));
    }

    #[test]
    fn word_encoding_uses_the_selected_execution_word_foundation() {
        let proof = dreamvm_term::execution_word_proof();
        for value in [FIXNUM_MIN, -1, 0, 1, FIXNUM_MAX] {
            let word = proof.small(value).expect("selected immediate");
            assert_eq!(
                proof.execution_bits(word),
                ((value as u64) << TAG_SHIFT) | SMALL_TAG
            );
            assert_eq!(
                proof.classify(word).expect("selected classification"),
                dreamvm_term::DecodedExecutionWord::Small(value)
            );
        }
        assert_eq!(SMALL_TAG, dreamvm_term::ExecutionPrimaryTag::Small.bits());
    }
}

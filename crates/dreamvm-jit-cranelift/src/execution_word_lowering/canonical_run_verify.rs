//! Independent inventory checks over completed canonical-run CLIF.
//!
//! This is not yet an admission proof: control-flow, receipt publication,
//! dominance and effect ordering must also be established before sealing.

use super::canonical_run_control::{CanonicalRunOperation, CanonicalRunSource};
use super::canonical_run_entry_adapter::{
    CanonicalRunHelpers, CanonicalRunPrefix, CanonicalTargetView,
};
use core::mem::offset_of;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Function, Inst, InstructionData, Opcode, Value, ValueDef,
    types::{I32, I64},
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::{dominator_tree::DominatorTree, flowgraph::ControlFlowGraph};
use dreamvm_bif_erlang::SelectedSmallArithmeticOperator as ScalarOp;
use dreamvm_ir::Register;
use dreamvm_native_code::CanonicalRunOutcome;
use dreamvm_native_statepoint::TransactionScalarInput;
use std::collections::BTreeSet;

fn constant(function: &Function, value: Value) -> Option<u64> {
    let ValueDef::Result(inst, _) = function.dfg.value_def(function.dfg.resolve_aliases(value))
    else {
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

fn load_from(function: &Function, value: Value, base: Value, offset: usize) -> bool {
    let ValueDef::Result(inst, _) = function.dfg.value_def(function.dfg.resolve_aliases(value))
    else {
        return false;
    };
    matches!(function.dfg.insts[inst], InstructionData::Load { opcode: Opcode::Load, arg, offset: actual, .. }
        if function.dfg.resolve_aliases(arg) == function.dfg.resolve_aliases(base)
            && i32::from(actual) == offset as i32)
}

fn helper_offsets(operation: CanonicalRunOperation) -> &'static [usize] {
    // These are semantic categories, not a producer receipt. The source
    // operation is independently reconstructed from its bound instruction.
    match operation {
        CanonicalRunOperation::Label => &[offset_of!(CanonicalRunHelpers, label)],
        CanonicalRunOperation::Line => &[offset_of!(CanonicalRunHelpers, line)],
        CanonicalRunOperation::IsTuple { .. } => &[offset_of!(CanonicalRunHelpers, is_tuple)],
        CanonicalRunOperation::IsNonemptyList { .. } => {
            &[offset_of!(CanonicalRunHelpers, is_nonempty_list)]
        }
        CanonicalRunOperation::IsReference { .. } => {
            &[offset_of!(CanonicalRunHelpers, is_reference)]
        }
        CanonicalRunOperation::TestArity { .. } => &[offset_of!(CanonicalRunHelpers, test_arity)],
        CanonicalRunOperation::IsLt { .. } => &[offset_of!(CanonicalRunHelpers, is_lt)],
        CanonicalRunOperation::SelectTupleArity { .. } => {
            &[offset_of!(CanonicalRunHelpers, select_tuple_arity)]
        }
        CanonicalRunOperation::SelfBif { .. } => &[offset_of!(CanonicalRunHelpers, self_bif)],
        CanonicalRunOperation::ExternalTail { .. } => {
            &[offset_of!(CanonicalRunHelpers, external_tail_prepare)]
        }
        CanonicalRunOperation::IsInteger { .. } => &[offset_of!(CanonicalRunHelpers, is_integer)],
        CanonicalRunOperation::IsNil { .. } => &[offset_of!(CanonicalRunHelpers, is_nil)],
        CanonicalRunOperation::IsGe { .. } => &[offset_of!(CanonicalRunHelpers, is_ge)],
        CanonicalRunOperation::MoveLiteral { .. } => {
            &[offset_of!(CanonicalRunHelpers, move_literal)]
        }
        CanonicalRunOperation::LoopRec { .. } => &[offset_of!(CanonicalRunHelpers, loop_rec)],
        CanonicalRunOperation::LoopRecEnd { .. } => {
            &[offset_of!(CanonicalRunHelpers, loop_rec_end)]
        }
        CanonicalRunOperation::RemoveMessage => &[offset_of!(CanonicalRunHelpers, remove_message)],
        CanonicalRunOperation::Wait { .. } => &[offset_of!(CanonicalRunHelpers, wait)],
        CanonicalRunOperation::Send => &[offset_of!(CanonicalRunHelpers, send)],
        CanonicalRunOperation::IsEqExact { .. } => &[offset_of!(CanonicalRunHelpers, is_eq_exact)],
        CanonicalRunOperation::TaggedTuple { .. } => {
            &[offset_of!(CanonicalRunHelpers, tagged_tuple)]
        }
        CanonicalRunOperation::PutTuple { .. } => &[offset_of!(CanonicalRunHelpers, put_tuple)],
        CanonicalRunOperation::SelectVal { .. } => &[offset_of!(CanonicalRunHelpers, select_val)],
        CanonicalRunOperation::Move { .. } => &[offset_of!(CanonicalRunHelpers, move_value)],
        CanonicalRunOperation::Swap { .. } => &[offset_of!(CanonicalRunHelpers, swap)],
        CanonicalRunOperation::TupleElement { .. } => {
            &[offset_of!(CanonicalRunHelpers, get_tuple_element)]
        }
        CanonicalRunOperation::InitYregs { .. } => &[offset_of!(CanonicalRunHelpers, init_yregs)],
        CanonicalRunOperation::Allocate { .. } => &[offset_of!(CanonicalRunHelpers, allocate)],
        CanonicalRunOperation::AllocateHeap { .. } => {
            &[offset_of!(CanonicalRunHelpers, allocate_heap)]
        }
        CanonicalRunOperation::Deallocate { .. } => &[offset_of!(CanonicalRunHelpers, deallocate)],
        CanonicalRunOperation::GetList { .. } => &[offset_of!(CanonicalRunHelpers, get_list)],
        CanonicalRunOperation::PutList { .. } => &[offset_of!(CanonicalRunHelpers, put_list)],
        CanonicalRunOperation::TestHeap { .. } => &[offset_of!(CanonicalRunHelpers, test_heap)],
        CanonicalRunOperation::TryBegin { .. } => &[offset_of!(CanonicalRunHelpers, try_begin)],
        CanonicalRunOperation::TryEnd { .. } => &[offset_of!(CanonicalRunHelpers, try_end)],
        CanonicalRunOperation::LocalCall { .. } => {
            &[offset_of!(CanonicalRunHelpers, local_call_prepare)]
        }
        CanonicalRunOperation::LocalTail { .. } | CanonicalRunOperation::CrossTail { .. } => {
            &[offset_of!(CanonicalRunHelpers, local_tail_prepare)]
        }
        CanonicalRunOperation::ExternalCall { .. } => {
            &[offset_of!(CanonicalRunHelpers, external_call_prepare)]
        }
        CanonicalRunOperation::FunCall { .. } => {
            &[offset_of!(CanonicalRunHelpers, fun_call_prepare)]
        }
        CanonicalRunOperation::Scalar { .. } => &[
            offset_of!(CanonicalRunHelpers, scalar_prepare),
            offset_of!(CanonicalRunHelpers, scalar_publish),
        ],
        CanonicalRunOperation::Return => &[offset_of!(CanonicalRunHelpers, return_restore)],
        CanonicalRunOperation::BeforeSource => &[],
    }
}

fn helper_operands(
    operation: CanonicalRunOperation,
    offset: usize,
) -> Option<Vec<(u64, cranelift_codegen::ir::Type)>> {
    use CanonicalRunOperation as O;
    let words = match operation {
        O::Label | O::Line | O::Return | O::RemoveMessage | O::Send => vec![],
        O::IsInteger { source, fail }
        | O::IsNil { source, fail }
        | O::IsTuple { source, fail }
        | O::IsNonemptyList { source, fail }
        | O::IsReference { source, fail } => vec![source, fail],
        O::TestArity {
            source,
            arity,
            fail,
        } => vec![source, arity, fail],
        O::IsLt {
            left,
            right,
            kinds,
            fail,
        }
        | O::IsGe {
            left,
            right,
            kinds,
            fail,
        } => vec![left, right, kinds, fail],
        O::SelfBif {
            coordinate,
            destination,
        } => vec![coordinate, destination],
        O::MoveLiteral {
            coordinate,
            destination,
        } => vec![coordinate, destination],
        O::LoopRec { destination, fail } => vec![destination, fail],
        O::LoopRecEnd { start } | O::Wait { start } => vec![start],
        O::IsEqExact {
            left,
            right,
            kinds,
            fail,
        } => vec![left, right, kinds, fail],
        O::TaggedTuple {
            source,
            arity,
            tag_coordinate,
            fail,
        } => vec![source, arity, tag_coordinate, fail],
        O::PutTuple {
            destination,
            operand_coordinate,
        } => vec![destination, operand_coordinate],
        O::SelectTupleArity {
            source,
            table_coordinate,
        }
        | O::SelectVal {
            source,
            table_coordinate,
        } => vec![source, table_coordinate],
        O::Move {
            source,
            destination,
        } => vec![source, destination],
        O::Swap { left, right } => vec![left, right],
        O::TupleElement {
            source,
            index,
            destination,
        } => vec![source, index, destination],
        O::InitYregs { mask } => return Some(vec![(mask, I64)]),
        O::Allocate { slots, live } => vec![slots, live],
        O::AllocateHeap { slots, words, live } => vec![slots, words, live],
        O::Deallocate { slots } => vec![slots],
        O::GetList { source, head, tail } => vec![source, head, tail],
        O::PutList {
            head,
            tail,
            destination,
            kinds,
        } => vec![head, tail, destination, kinds],
        O::TestHeap { words, live } => vec![words, live],
        O::TryBegin { y, handler } => vec![y, handler],
        O::TryEnd { y } => vec![y],
        O::LocalCall { label, arity }
        | O::LocalTail { label, arity, .. }
        | O::CrossTail { label, arity } => vec![label, arity],
        O::ExternalTail { coordinate, arity } | O::ExternalCall { coordinate, arity } => {
            vec![coordinate, arity]
        }
        O::FunCall { register, arity } => vec![register, arity],
        O::Scalar {
            inputs,
            destination,
            live,
            ..
        } => {
            if offset == offset_of!(CanonicalRunHelpers, scalar_publish) {
                vec![destination, live]
            } else if offset == offset_of!(CanonicalRunHelpers, scalar_prepare) {
                let mut words = [0u32; 3];
                for (index, input) in inputs.into_iter().enumerate() {
                    words[index] = match input {
                        TransactionScalarInput::Register(Register::X(n)) => u32::from(n),
                        TransactionScalarInput::Register(Register::Y(n)) => {
                            (1 << 31) | u32::from(n)
                        }
                        TransactionScalarInput::Small(_) => {
                            words[2] |= 1 << index;
                            0
                        }
                    };
                }
                words.to_vec()
            } else {
                return None;
            }
        }
        O::BeforeSource => return None,
    };
    Some(
        words
            .into_iter()
            .map(|word| (u64::from(word), I32))
            .collect(),
    )
}

/// Reject memory accesses outside the bounded run exchange. This is an
/// inventory check only; later proof must establish the use and ordering of
/// every accepted access.
pub(crate) fn audit_completed_memory(function: &Function) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let Some(&run) = function.dfg.block_params(entry).first() else {
        return false;
    };
    let helper_start = offset_of!(CanonicalRunPrefix, helpers);
    let helper_end = helper_start + core::mem::size_of::<CanonicalRunHelpers>();
    let target = offset_of!(CanonicalRunPrefix, target);
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let inst = Inst::from_u32(index);
        let opcode = function.dfg.insts[inst].opcode();
        if !opcode.can_load() && !opcode.can_store() {
            continue;
        }
        if function.layout.inst_block(inst).is_none()
            || function.dfg.insts[inst].memflags_data(&function.dfg)
                != Some(cranelift_codegen::ir::MemFlagsData::new())
        {
            return false;
        }
        let (base, offset, ty, write) = match function.dfg.insts[inst] {
            InstructionData::Load {
                opcode: Opcode::Load,
                arg,
                offset,
                ..
            } => {
                let Some(&result) = function.dfg.inst_results(inst).first() else {
                    return false;
                };
                (
                    arg,
                    i32::from(offset),
                    function.dfg.value_type(result),
                    false,
                )
            }
            InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } => (
                args[1],
                i32::from(offset),
                function.dfg.value_type(args[0]),
                true,
            ),
            _ => return false,
        };
        if function.dfg.resolve_aliases(base) != function.dfg.resolve_aliases(run) || offset < 0 {
            return false;
        }
        let offset = offset as usize;
        let permitted = if write {
            (ty == I32
                && [
                    offset_of!(CanonicalRunPrefix, source_ordinal),
                    offset_of!(CanonicalRunPrefix, source_ip),
                    offset_of!(CanonicalRunPrefix, paid_phase),
                ]
                .contains(&offset))
                || (ty == I64
                    && [
                        offset_of!(CanonicalRunPrefix, scalar_inputs),
                        offset_of!(CanonicalRunPrefix, scalar_inputs) + 8,
                        offset_of!(CanonicalRunPrefix, scalar_result),
                    ]
                    .contains(&offset))
        } else {
            (ty == I64
                && ((helper_start..helper_end).contains(&offset)
                    && (offset - helper_start) % 8 == 0
                    || [
                        target + offset_of!(CanonicalTargetView, entry),
                        target + offset_of!(CanonicalTargetView, code),
                        offset_of!(CanonicalRunPrefix, scalar_inputs),
                        offset_of!(CanonicalRunPrefix, scalar_inputs) + 8,
                    ]
                    .contains(&offset)))
                || (ty == I32
                    && [
                        target + offset_of!(CanonicalTargetView, ordinal),
                        offset_of!(CanonicalRunPrefix, predicate),
                    ]
                    .contains(&offset))
        };
        if !permitted {
            return false;
        }
    }
    true
}

/// Check each source's exact unpublished receipt dominates its typed helper
/// calls, including loops that could otherwise reuse a stale receipt. This does
/// not yet prove instruction steps, postludes or outcome propagation.
pub(crate) fn audit_source_receipts(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let Some(&run) = function.dfg.block_params(entry).first() else {
        return false;
    };
    let mut stores = vec![None; sources.len()];
    let mut other_receipts = BTreeSet::new();
    for block in function.layout.blocks() {
        let instructions: Vec<_> = function.layout.block_insts(block).collect();
        for (position, &inst) in instructions.iter().enumerate() {
            let InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } = function.dfg.insts[inst]
            else {
                continue;
            };
            if function.dfg.resolve_aliases(args[1]) != function.dfg.resolve_aliases(run) {
                continue;
            }
            let offset = i32::from(offset);
            if offset == offset_of!(CanonicalRunPrefix, source_ip) as i32
                || offset == offset_of!(CanonicalRunPrefix, paid_phase) as i32
            {
                other_receipts.insert(inst);
            }
            if offset != offset_of!(CanonicalRunPrefix, source_ordinal) as i32 {
                continue;
            }
            let Some(index) = constant(function, args[0]).and_then(|n| usize::try_from(n).ok())
            else {
                return false;
            };
            let Some(source) = sources
                .get(index)
                .filter(|source| source.ordinal as usize == index)
            else {
                return false;
            };
            if stores[index].is_some() || position + 2 >= instructions.len() {
                return false;
            }
            let ip_store = instructions[position + 1];
            let phase_store = instructions[position + 2];
            let exact_store = |inst, expected_offset, expected_value| match function.dfg.insts[inst]
            {
                InstructionData::Store {
                    opcode: Opcode::Store,
                    args,
                    offset,
                    ..
                } => {
                    function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run)
                        && i32::from(offset) == expected_offset as i32
                        && constant(function, args[0]) == Some(expected_value)
                }
                _ => false,
            };
            if !exact_store(
                ip_store,
                offset_of!(CanonicalRunPrefix, source_ip),
                u64::from(source.ip),
            ) || !exact_store(phase_store, offset_of!(CanonicalRunPrefix, paid_phase), 0)
            {
                return false;
            }
            stores[index] = Some((block, inst, ip_store, phase_store));
        }
    }
    if stores.iter().any(Option::is_none)
        || sources.len().checked_mul(2) != Some(other_receipts.len())
    {
        return false;
    }
    let cfg = ControlFlowGraph::with_function(function);
    let dom = DominatorTree::with_function(function, &cfg);
    let mut remaining_work = dreamvm_native_statepoint::TRANSACTION_RETURN_PATH_WORK_LIMIT;
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let inst = Inst::from_u32(index);
        if function.dfg.insts[inst].opcode() != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(inst);
        if args.len() < 4 {
            return false;
        }
        // Child entry uses a target-view ordinal. Its CallReady dominance and
        // paired target view require the separate call-transfer proof.
        let Some(ordinal) = constant(function, args[3]).and_then(|n| usize::try_from(n).ok())
        else {
            continue;
        };
        let Some((block, ordinal_store, ip_store, phase_store)) =
            stores.get(ordinal).copied().flatten()
        else {
            return false;
        };
        if !dom.dominates(ordinal_store, inst, &function.layout)
            || !dom.dominates(ip_store, inst, &function.layout)
            || !dom.dominates(phase_store, inst, &function.layout)
        {
            return false;
        }
        let Some(call_block) = function.layout.inst_block(inst) else {
            return false;
        };
        let mut pending: Vec<_> = cfg.succ_iter(call_block).collect();
        let mut seen = BTreeSet::new();
        while let Some(next) = pending.pop() {
            let Some(remaining) = remaining_work.checked_sub(1) else {
                return false;
            };
            remaining_work = remaining;
            if next == block {
                continue;
            }
            if next == call_block {
                return false;
            }
            if seen.insert(next) {
                pending.extend(cfg.succ_iter(next));
            }
        }
    }
    true
}

/// Check every literal exchange write against its exact bound scalar input.
/// Arithmetic result stores still require a separate dataflow proof.
pub(crate) fn audit_scalar_inputs(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let Some(&run) = function.dfg.block_params(entry).first() else {
        return false;
    };
    for block in function.layout.blocks() {
        let mut source = None;
        let mut written = [false; 2];
        let mut prepared = false;
        for inst in function.layout.block_insts(block) {
            match function.dfg.insts[inst] {
                InstructionData::Store {
                    opcode: Opcode::Store,
                    args,
                    offset,
                    ..
                } if function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run) => {
                    let offset = i32::from(offset);
                    if offset == offset_of!(CanonicalRunPrefix, source_ordinal) as i32 {
                        let Some(index) =
                            constant(function, args[0]).and_then(|n| usize::try_from(n).ok())
                        else {
                            return false;
                        };
                        source = sources.get(index);
                    }
                    let input_offset =
                        offset - offset_of!(CanonicalRunPrefix, scalar_inputs) as i32;
                    if input_offset != 0 && input_offset != 8 {
                        continue;
                    }
                    if prepared {
                        return false;
                    }
                    let slot = (input_offset / 8) as usize;
                    let Some(CanonicalRunSource {
                        operation: CanonicalRunOperation::Scalar { inputs, .. },
                        ..
                    }) = source
                    else {
                        return false;
                    };
                    let TransactionScalarInput::Small(value) = inputs[slot] else {
                        return false;
                    };
                    if written[slot] || constant(function, args[0]) != Some(value as u64) {
                        return false;
                    }
                    written[slot] = true;
                }
                InstructionData::CallIndirect {
                    opcode: Opcode::CallIndirect,
                    ..
                } => {
                    let args = function.dfg.inst_args(inst);
                    if args.is_empty()
                        || !load_from(
                            function,
                            args[0],
                            run,
                            offset_of!(CanonicalRunPrefix, helpers)
                                + offset_of!(CanonicalRunHelpers, scalar_prepare),
                        )
                    {
                        continue;
                    }
                    if prepared {
                        return false;
                    }
                    let Some(CanonicalRunSource {
                        operation: CanonicalRunOperation::Scalar { inputs, .. },
                        ..
                    }) = source
                    else {
                        return false;
                    };
                    for (index, input) in inputs.iter().enumerate() {
                        if written[index] != matches!(input, TransactionScalarInput::Small(_)) {
                            return false;
                        }
                    }
                    prepared = true;
                }
                _ => {}
            }
        }
        if written.iter().any(|written| *written) && !prepared {
            return false;
        }
    }
    true
}

fn compare(
    function: &Function,
    condition: Value,
    value: Value,
    expected: u64,
    expected_cond: IntCC,
) -> bool {
    let ValueDef::Result(inst, _) = function
        .dfg
        .value_def(function.dfg.resolve_aliases(condition))
    else {
        return false;
    };
    matches!(function.dfg.insts[inst], InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args }
        if cond == expected_cond && function.dfg.resolve_aliases(args[0]) == function.dfg.resolve_aliases(value)
            && constant(function, args[1]) == Some(expected))
}

fn return_value(function: &Function, block: cranelift_codegen::ir::Block, value: Value) -> bool {
    let Some(last) = function.layout.last_inst(block) else {
        return false;
    };
    function.dfg.insts[last].opcode() == Opcode::Return
        && function.dfg.inst_args(last).len() == 1
        && function
            .dfg
            .resolve_aliases(function.dfg.inst_args(last)[0])
            == function.dfg.resolve_aliases(value)
}

fn starts_source(
    function: &Function,
    block: cranelift_codegen::ir::Block,
    run: Value,
    ordinal: u32,
) -> bool {
    function
        .layout
        .block_insts(block)
        .any(|inst| match function.dfg.insts[inst] {
            InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } => {
                function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run)
                    && i32::from(offset) == offset_of!(CanonicalRunPrefix, source_ordinal) as i32
                    && constant(function, args[0]) == Some(u64::from(ordinal))
            }
            _ => false,
        })
}

/// Verify ordinary helper result branches and their original source edges.
/// Scalar preparation and call/return transfers have separate proof rules.
pub(crate) fn audit_helper_outcomes(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let Some(&run) = function.dfg.block_params(entry).first() else {
        return false;
    };
    let cfg = ControlFlowGraph::with_function(function);
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let call = Inst::from_u32(index);
        if function.dfg.insts[call].opcode() != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(call);
        if args.len() < 4 {
            return false;
        }
        let Some(ordinal) = constant(function, args[3]).and_then(|n| usize::try_from(n).ok())
        else {
            continue;
        };
        let Some(source) = sources.get(ordinal) else {
            return false;
        };
        if matches!(
            source.operation,
            CanonicalRunOperation::LocalCall { .. }
                | CanonicalRunOperation::ExternalCall { .. }
                | CanonicalRunOperation::FunCall { .. }
                | CanonicalRunOperation::LocalTail { .. }
                | CanonicalRunOperation::CrossTail { .. }
                | CanonicalRunOperation::ExternalTail { .. }
                | CanonicalRunOperation::Return
                | CanonicalRunOperation::Wait { .. }
        ) {
            continue;
        }
        if matches!(source.operation, CanonicalRunOperation::Scalar { .. })
            && load_from(
                function,
                args[0],
                run,
                offset_of!(CanonicalRunPrefix, helpers)
                    + offset_of!(CanonicalRunHelpers, scalar_prepare),
            )
        {
            continue;
        }
        let Some(block) = function.layout.inst_block(call) else {
            return false;
        };
        let Some(last) = function.layout.last_inst(block) else {
            return false;
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[last] else {
            return false;
        };
        let Some(&result) = function.dfg.inst_results(call).first() else {
            return false;
        };
        if !compare(
            function,
            arg,
            result,
            CanonicalRunOutcome::Continue as u64,
            IntCC::Equal,
        ) || !return_value(function, blocks[1].block(&function.dfg.value_lists), result)
        {
            return false;
        }
        let success = blocks[0].block(&function.dfg.value_lists);
        if !matches!(source.operation, CanonicalRunOperation::Scalar { .. }) {
            let mut predecessors = cfg.pred_iter(success);
            if predecessors.next().is_none_or(|pred| pred.inst != last)
                || predecessors.next().is_some()
            {
                return false;
            }
        }
        if matches!(source.operation, CanonicalRunOperation::Scalar { .. }) {
            if !source
                .successor
                .is_some_and(|next| starts_source(function, success, run, next))
            {
                return false;
            }
        } else if matches!(
            source.operation,
            CanonicalRunOperation::TaggedTuple { .. }
                | CanonicalRunOperation::IsEqExact { .. }
                | CanonicalRunOperation::LoopRec { .. }
                | CanonicalRunOperation::IsTuple { .. }
                | CanonicalRunOperation::IsNonemptyList { .. }
                | CanonicalRunOperation::IsReference { .. }
                | CanonicalRunOperation::TestArity { .. }
                | CanonicalRunOperation::IsLt { .. }
                | CanonicalRunOperation::IsInteger { .. }
                | CanonicalRunOperation::IsNil { .. }
                | CanonicalRunOperation::IsGe { .. }
        ) {
            let Some(last) = function.layout.last_inst(success) else {
                return false;
            };
            let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[last] else {
                return false;
            };
            let ValueDef::Result(compare_inst, _) =
                function.dfg.value_def(function.dfg.resolve_aliases(arg))
            else {
                return false;
            };
            let InstructionData::IntCompare {
                opcode: Opcode::Icmp,
                cond: IntCC::NotEqual,
                args,
            } = function.dfg.insts[compare_inst]
            else {
                return false;
            };
            if constant(function, args[1]) != Some(0)
                || !load_from(
                    function,
                    args[0],
                    run,
                    offset_of!(CanonicalRunPrefix, predicate),
                )
                || definition(function, args[0]).and_then(|inst| function.layout.inst_block(inst))
                    != Some(success)
                || !source.successor.is_some_and(|next| {
                    starts_source(
                        function,
                        blocks[0].block(&function.dfg.value_lists),
                        run,
                        next,
                    )
                })
            {
                return false;
            }
            let failure = blocks[1].block(&function.dfg.value_lists);
            match source.failure {
                Some(next) if starts_source(function, failure, run, next) => {}
                None if constant_return(function, failure, CanonicalRunOutcome::Handoff) => {}
                _ => return false,
            }
        } else if matches!(
            source.operation,
            CanonicalRunOperation::SelectVal { .. }
                | CanonicalRunOperation::SelectTupleArity { .. }
        ) {
            let mut current = success;
            for &(case, target) in &source.select_targets {
                let Some(last) = function.layout.last_inst(current) else {
                    return false;
                };
                let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[last] else {
                    return false;
                };
                let ValueDef::Result(cmp, _) =
                    function.dfg.value_def(function.dfg.resolve_aliases(arg))
                else {
                    return false;
                };
                let InstructionData::IntCompare {
                    opcode: Opcode::Icmp,
                    cond: IntCC::Equal,
                    args,
                } = function.dfg.insts[cmp]
                else {
                    return false;
                };
                if constant(function, args[1]) != Some(u64::from(case))
                    || !load_from(
                        function,
                        args[0],
                        run,
                        offset_of!(CanonicalRunPrefix, predicate),
                    )
                    || definition(function, args[0])
                        .and_then(|inst| function.layout.inst_block(inst))
                        != Some(success)
                    || !starts_source(
                        function,
                        blocks[0].block(&function.dfg.value_lists),
                        run,
                        target,
                    )
                {
                    return false;
                }
                current = blocks[1].block(&function.dfg.value_lists);
                let mut predecessors = cfg.pred_iter(current);
                if predecessors.next().is_none_or(|pred| pred.inst != last)
                    || predecessors.next().is_some()
                {
                    return false;
                }
            }
            let Some(last) = function.layout.last_inst(current) else {
                return false;
            };
            if function.dfg.insts[last].opcode() != Opcode::Return
                || function
                    .dfg
                    .inst_args(last)
                    .first()
                    .and_then(|&value| constant(function, value))
                    != Some(CanonicalRunOutcome::ProtocolError as u64)
            {
                return false;
            }
        } else {
            let Some(last) = function.layout.last_inst(success) else {
                return false;
            };
            let InstructionData::Jump { destination, .. } = function.dfg.insts[last] else {
                return false;
            };
            if !source.successor.is_some_and(|next| {
                starts_source(
                    function,
                    destination.block(&function.dfg.value_lists),
                    run,
                    next,
                )
            }) {
                return false;
            }
        }
    }
    true
}

fn definition(function: &Function, value: Value) -> Option<Inst> {
    match function.dfg.value_def(function.dfg.resolve_aliases(value)) {
        ValueDef::Result(inst, _) => Some(inst),
        _ => None,
    }
}

fn binary(function: &Function, value: Value, opcode: Opcode) -> Option<[Value; 2]> {
    let inst = definition(function, value)?;
    match function.dfg.insts[inst] {
        InstructionData::Binary {
            opcode: actual,
            args,
        } if actual == opcode => Some(args),
        _ => None,
    }
}

fn constant_return(
    function: &Function,
    block: cranelift_codegen::ir::Block,
    outcome: CanonicalRunOutcome,
) -> bool {
    let Some(last) = function.layout.last_inst(block) else {
        return false;
    };
    function.dfg.insts[last].opcode() == Opcode::Return
        && function.dfg.inst_args(last).len() == 1
        && function
            .dfg
            .inst_args(last)
            .first()
            .and_then(|&value| constant(function, value))
            == Some(outcome as u64)
}

/// Check scalar preparation, exact arithmetic and range guards against the
/// independently bound BIF and operands. The publish helper owns the original
/// source step and postlude; overflow resumes before the untouched source.
pub(crate) fn audit_scalar_flow(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let Some(&run) = function.dfg.block_params(entry).first() else {
        return false;
    };
    let cfg = ControlFlowGraph::with_function(function);
    let mut covered_stores = BTreeSet::new();
    let mut covered_publishes = BTreeSet::new();
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let prepare = Inst::from_u32(index);
        if function.dfg.insts[prepare].opcode() != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(prepare);
        if args.len() < 4
            || !load_from(
                function,
                args[0],
                run,
                offset_of!(CanonicalRunPrefix, helpers)
                    + offset_of!(CanonicalRunHelpers, scalar_prepare),
            )
        {
            continue;
        }
        let Some(source) = constant(function, args[3])
            .and_then(|value| usize::try_from(value).ok())
            .and_then(|index| sources.get(index))
        else {
            return false;
        };
        let CanonicalRunOperation::Scalar { operator, .. } = source.operation else {
            return false;
        };
        if source.debit != 0 {
            return false;
        }
        let Some(block) = function.layout.inst_block(prepare) else {
            return false;
        };
        let Some(branch) = function.layout.last_inst(block) else {
            return false;
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
            return false;
        };
        let Some(&result) = function.dfg.inst_results(prepare).first() else {
            return false;
        };
        if !compare(
            function,
            arg,
            result,
            CanonicalRunOutcome::Continue as u64,
            IntCC::Equal,
        ) || !return_value(function, blocks[1].block(&function.dfg.value_lists), result)
        {
            return false;
        }
        let calculate = blocks[0].block(&function.dfg.value_lists);
        if function
            .layout
            .block_insts(calculate)
            .any(|inst| function.dfg.insts[inst].opcode().is_call())
        {
            return false;
        }
        let mut predecessors = cfg.pred_iter(calculate);
        if predecessors.next().is_none_or(|pred| pred.inst != branch)
            || predecessors.next().is_some()
        {
            return false;
        }
        let Some(branch) = function.layout.last_inst(calculate) else {
            return false;
        };
        let InstructionData::Brif {
            arg: fits, blocks, ..
        } = function.dfg.insts[branch]
        else {
            return false;
        };
        let publish = blocks[0].block(&function.dfg.value_lists);
        if !constant_return(
            function,
            blocks[1].block(&function.dfg.value_lists),
            CanonicalRunOutcome::BeforeSource,
        ) {
            return false;
        }
        let mut predecessors = cfg.pred_iter(publish);
        if predecessors.next().is_none_or(|pred| pred.inst != branch)
            || predecessors.next().is_some()
        {
            return false;
        }
        let mut result_stores = function.layout.block_insts(publish).filter_map(|inst| {
            match function.dfg.insts[inst] {
                InstructionData::Store {
                    opcode: Opcode::Store,
                    args,
                    offset,
                    ..
                } if function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run)
                    && i32::from(offset)
                        == offset_of!(CanonicalRunPrefix, scalar_result) as i32 =>
                {
                    Some((inst, args[0]))
                }
                _ => None,
            }
        });
        let Some((store, value)) = result_stores.next() else {
            return false;
        };
        if result_stores.next().is_some() {
            return false;
        }
        let publishes: Vec<_> = function
            .layout
            .block_insts(publish)
            .filter(|&inst| {
                if function.dfg.insts[inst].opcode() != Opcode::CallIndirect {
                    return false;
                }
                let args = function.dfg.inst_args(inst);
                !args.is_empty()
                    && load_from(
                        function,
                        args[0],
                        run,
                        offset_of!(CanonicalRunPrefix, helpers)
                            + offset_of!(CanonicalRunHelpers, scalar_publish),
                    )
            })
            .collect();
        if publishes.len() != 1
            || !function
                .layout
                .block_insts(publish)
                .take_while(|&inst| inst != publishes[0])
                .any(|inst| inst == store)
            || !covered_stores.insert(store)
            || !covered_publishes.insert(publishes[0])
        {
            return false;
        }
        let publish_args = function.dfg.inst_args(publishes[0]);
        if publish_args.len() < 4
            || constant(function, publish_args[3]) != Some(u64::from(source.ordinal))
        {
            return false;
        }
        let opcode = match operator {
            ScalarOp::Add => Opcode::Iadd,
            ScalarOp::Subtract => Opcode::Isub,
            ScalarOp::Multiply => Opcode::Imul,
            ScalarOp::BitAnd => Opcode::Band,
            ScalarOp::BitOr => Opcode::Bor,
            ScalarOp::BitXor => Opcode::Bxor,
            ScalarOp::Divide | ScalarOp::Remainder => return false,
        };
        let Some([left, right]) = binary(function, value, opcode) else {
            return false;
        };
        let Some(arithmetic) = definition(function, value) else {
            return false;
        };
        if !load_from(
            function,
            left,
            run,
            offset_of!(CanonicalRunPrefix, scalar_inputs),
        ) || !load_from(
            function,
            right,
            run,
            offset_of!(CanonicalRunPrefix, scalar_inputs) + 8,
        ) || function.layout.inst_block(arithmetic) != Some(calculate)
        {
            return false;
        }
        for operand in [left, right] {
            let Some(load) = definition(function, operand) else {
                return false;
            };
            if function.layout.inst_block(load) != Some(calculate)
                || !function
                    .layout
                    .block_insts(calculate)
                    .take_while(|&inst| inst != arithmetic)
                    .any(|inst| inst == load)
            {
                return false;
            }
        }
        let (range, wide) = if operator == ScalarOp::Multiply {
            let Some([range, wide]) = binary(function, fits, Opcode::Band) else {
                return false;
            };
            (range, Some(wide))
        } else {
            (fits, None)
        };
        let Some(range_inst) = definition(function, range) else {
            return false;
        };
        let InstructionData::IntCompare {
            opcode: Opcode::Icmp,
            cond: IntCC::UnsignedLessThanOrEqual,
            args,
        } = function.dfg.insts[range_inst]
        else {
            return false;
        };
        if constant(function, args[1])
            != Some((dreamvm_term::fixnum::FIXNUM_MAX - dreamvm_term::fixnum::FIXNUM_MIN) as u64)
        {
            return false;
        }
        let Some([biased_value, bias]) = binary(function, args[0], Opcode::Iadd) else {
            return false;
        };
        if function.dfg.resolve_aliases(biased_value) != function.dfg.resolve_aliases(value)
            || constant(function, bias) != Some((-dreamvm_term::fixnum::FIXNUM_MIN) as u64)
        {
            return false;
        }
        if let Some(wide) = wide {
            let Some(wide_inst) = definition(function, wide) else {
                return false;
            };
            let InstructionData::IntCompare {
                opcode: Opcode::Icmp,
                cond: IntCC::Equal,
                args,
            } = function.dfg.insts[wide_inst]
            else {
                return false;
            };
            let Some(high) = binary(function, args[0], Opcode::Smulhi) else {
                return false;
            };
            let Some(sign) = binary(function, args[1], Opcode::Sshr) else {
                return false;
            };
            if high.map(|v| function.dfg.resolve_aliases(v))
                != [left, right].map(|v| function.dfg.resolve_aliases(v))
                || function.dfg.resolve_aliases(sign[0]) != function.dfg.resolve_aliases(value)
                || constant(function, sign[1]) != Some(63)
            {
                return false;
            }
        }
    }
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let inst = Inst::from_u32(index);
        match function.dfg.insts[inst] {
            InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } if function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run)
                && i32::from(offset) == offset_of!(CanonicalRunPrefix, scalar_result) as i32
                && !covered_stores.contains(&inst) =>
            {
                return false;
            }
            InstructionData::CallIndirect {
                opcode: Opcode::CallIndirect,
                ..
            } => {
                let args = function.dfg.inst_args(inst);
                if !args.is_empty()
                    && load_from(
                        function,
                        args[0],
                        run,
                        offset_of!(CanonicalRunPrefix, helpers)
                            + offset_of!(CanonicalRunHelpers, scalar_publish),
                    )
                    && !covered_publishes.contains(&inst)
                {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// Prove self-tail calls reuse the current machine frame only after the
/// canonical tail transition and exact code/entry check.
pub(crate) fn audit_tail_transfers(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let params = function.dfg.block_params(entry);
    if params.len() != 3 {
        return false;
    }
    let (run, code) = (params[0], params[1]);
    let cfg = ControlFlowGraph::with_function(function);
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let prepare = Inst::from_u32(index);
        if function.dfg.insts[prepare].opcode() != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(prepare);
        if args.len() < 4
            || !(load_from(
                function,
                args[0],
                run,
                offset_of!(CanonicalRunPrefix, helpers)
                    + offset_of!(CanonicalRunHelpers, local_tail_prepare),
            ) || load_from(
                function,
                args[0],
                run,
                offset_of!(CanonicalRunPrefix, helpers)
                    + offset_of!(CanonicalRunHelpers, external_tail_prepare),
            ))
        {
            continue;
        }
        let Some(source) = constant(function, args[3])
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| sources.get(n))
        else {
            return false;
        };
        if source.debit != 1 {
            return false;
        }
        let Some(block) = function.layout.inst_block(prepare) else {
            return false;
        };
        if matches!(
            source.operation,
            CanonicalRunOperation::CrossTail { .. } | CanonicalRunOperation::ExternalTail { .. }
        ) {
            let Some(&result) = function.dfg.inst_results(prepare).first() else {
                return false;
            };
            if !return_value(function, block, result) {
                return false;
            }
            continue;
        }
        let CanonicalRunOperation::LocalTail {
            entry: target_entry,
            ..
        } = source.operation
        else {
            return false;
        };
        let Some(branch) = function.layout.last_inst(block) else {
            return false;
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
            return false;
        };
        let Some(&result) = function.dfg.inst_results(prepare).first() else {
            return false;
        };
        if !compare(
            function,
            arg,
            result,
            CanonicalRunOutcome::TailReady as u64,
            IntCC::Equal,
        ) || !return_value(function, blocks[1].block(&function.dfg.value_lists), result)
        {
            return false;
        }
        let check = blocks[0].block(&function.dfg.value_lists);
        let mut predecessors = cfg.pred_iter(check);
        if predecessors.next().is_none_or(|pred| pred.inst != branch)
            || predecessors.next().is_some()
        {
            return false;
        }
        let Some(branch) = function.layout.last_inst(check) else {
            return false;
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
            return false;
        };
        let Some([same_code, same_entry]) = binary(function, arg, Opcode::Band) else {
            return false;
        };
        let Some(compare_inst) = definition(function, same_code) else {
            return false;
        };
        let InstructionData::IntCompare {
            opcode: Opcode::Icmp,
            cond: IntCC::Equal,
            args,
        } = function.dfg.insts[compare_inst]
        else {
            return false;
        };
        let target = offset_of!(CanonicalRunPrefix, target);
        if !load_from(
            function,
            args[0],
            run,
            target + offset_of!(CanonicalTargetView, code),
        ) || definition(function, args[0]).and_then(|inst| function.layout.inst_block(inst))
            != Some(check)
            || function.dfg.resolve_aliases(args[1]) != function.dfg.resolve_aliases(code)
        {
            return false;
        }
        let Some(compare_inst) = definition(function, same_entry) else {
            return false;
        };
        let InstructionData::IntCompare {
            opcode: Opcode::Icmp,
            cond: IntCC::Equal,
            args,
        } = function.dfg.insts[compare_inst]
        else {
            return false;
        };
        if !load_from(
            function,
            args[0],
            run,
            target + offset_of!(CanonicalTargetView, ordinal),
        ) || definition(function, args[0]).and_then(|inst| function.layout.inst_block(inst))
            != Some(check)
            || constant(function, args[1]) != Some(u64::from(target_entry))
            || !starts_source(
                function,
                blocks[0].block(&function.dfg.value_lists),
                run,
                target_entry,
            )
            || !constant_return(
                function,
                blocks[1].block(&function.dfg.value_lists),
                CanonicalRunOutcome::TailReady,
            )
            || function
                .layout
                .block_insts(check)
                .any(|inst| function.dfg.insts[inst].opcode().is_call())
        {
            return false;
        }
    }
    true
}

/// Verify the immediate committed-call and child-return transfer. This proof
/// does not itself qualify the callee binding, source preflight or entire CFG.
pub(crate) fn audit_child_transfers(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let Some(&run) = function.dfg.block_params(entry).first() else {
        return false;
    };
    let cfg = ControlFlowGraph::with_function(function);
    let target_offset =
        offset_of!(CanonicalRunPrefix, target) + offset_of!(CanonicalTargetView, entry);
    let mut covered_prepares = BTreeSet::new();
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let child = Inst::from_u32(index);
        if function.dfg.insts[child].opcode() != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(child);
        if args.is_empty() || !load_from(function, args[0], run, target_offset) {
            continue;
        }
        let Some(child_block) = function.layout.inst_block(child) else {
            return false;
        };
        if args.len() != 4 {
            return false;
        }
        for value in [args[0], args[2], args[3]] {
            let ValueDef::Result(load, _) =
                function.dfg.value_def(function.dfg.resolve_aliases(value))
            else {
                return false;
            };
            if function.layout.inst_block(load) != Some(child_block)
                || !function
                    .layout
                    .block_insts(child_block)
                    .take_while(|&inst| inst != child)
                    .any(|inst| inst == load)
            {
                return false;
            }
        }
        let Some(child_branch) = function.layout.last_inst(child_block) else {
            return false;
        };
        let InstructionData::Brif {
            arg: child_condition,
            blocks: child_edges,
            ..
        } = function.dfg.insts[child_branch]
        else {
            return false;
        };
        let Some(&child_result) = function.dfg.inst_results(child).first() else {
            return false;
        };
        if !compare(
            function,
            child_condition,
            child_result,
            CanonicalRunOutcome::ReturnRestored as u64,
            IntCC::Equal,
        ) {
            return false;
        }
        let tail_check = child_edges[1].block(&function.dfg.value_lists);
        let Some(tail_branch) = function.layout.last_inst(tail_check) else {
            return false;
        };
        let InstructionData::Brif {
            arg: tail_condition,
            blocks: tail_edges,
            ..
        } = function.dfg.insts[tail_branch]
        else {
            return false;
        };
        if !compare(
            function,
            tail_condition,
            child_result,
            CanonicalRunOutcome::TailReady as u64,
            IntCC::Equal,
        ) || tail_edges[0].block(&function.dfg.value_lists) != child_block
            || !return_value(
                function,
                tail_edges[1].block(&function.dfg.value_lists),
                child_result,
            )
            || function
                .layout
                .block_insts(tail_check)
                .any(|inst| function.dfg.insts[inst].opcode().is_call())
        {
            return false;
        }
        let mut tail_predecessors = cfg.pred_iter(tail_check);
        if tail_predecessors
            .next()
            .is_none_or(|pred| pred.inst != child_branch)
            || tail_predecessors.next().is_some()
        {
            return false;
        }
        let predecessors: Vec<_> = cfg.pred_iter(child_block).collect();
        if predecessors.len() != 2
            || predecessors
                .iter()
                .filter(|pred| pred.inst == tail_branch)
                .count()
                != 1
        {
            return false;
        }
        let Some(predecessor) = predecessors.iter().find(|pred| pred.inst != tail_branch) else {
            return false;
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[predecessor.inst] else {
            return false;
        };
        if blocks[0].block(&function.dfg.value_lists) != child_block {
            return false;
        }
        let failure = blocks[1].block(&function.dfg.value_lists);
        let prepares: Vec<_> = function
            .layout
            .block_insts(predecessor.block)
            .take_while(|&inst| inst != predecessor.inst)
            .filter(|&inst| function.dfg.insts[inst].opcode() == Opcode::CallIndirect)
            .collect();
        if prepares.len() != 1 {
            return false;
        }
        let prepare = prepares[0];
        if !covered_prepares.insert(prepare) {
            return false;
        }
        let Some(&prepare_result) = function.dfg.inst_results(prepare).first() else {
            return false;
        };
        if !compare(
            function,
            arg,
            prepare_result,
            CanonicalRunOutcome::CallReady as u64,
            IntCC::Equal,
        ) || !return_value(function, failure, prepare_result)
        {
            return false;
        }
        let prepare_args = function.dfg.inst_args(prepare);
        let Some(source) = prepare_args
            .get(3)
            .and_then(|&value| constant(function, value))
            .and_then(|value| usize::try_from(value).ok())
            .and_then(|index| sources.get(index))
        else {
            return false;
        };
        if !matches!(
            source.operation,
            CanonicalRunOperation::LocalCall { .. }
                | CanonicalRunOperation::ExternalCall { .. }
                | CanonicalRunOperation::FunCall { .. }
        ) {
            return false;
        }
        let Some(successor) = source.successor else {
            return false;
        };
        let next = child_edges[0].block(&function.dfg.value_lists);
        let exact_successor =
            function
                .layout
                .block_insts(next)
                .any(|inst| match function.dfg.insts[inst] {
                    InstructionData::Store {
                        opcode: Opcode::Store,
                        args,
                        offset,
                        ..
                    } => {
                        function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run)
                            && i32::from(offset)
                                == offset_of!(CanonicalRunPrefix, source_ordinal) as i32
                            && constant(function, args[0]) == Some(u64::from(successor))
                    }
                    _ => false,
                });
        if !exact_successor {
            return false;
        }
        // No callback may replace the paired view between the ready guard and
        // its use. Child entry is the only call in its block.
        if function
            .layout
            .block_insts(child_block)
            .filter(|&inst| function.dfg.insts[inst].opcode().is_call())
            .count()
            != 1
        {
            return false;
        }
    }
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let inst = Inst::from_u32(index);
        if function.dfg.insts[inst].opcode() != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(inst);
        if args.is_empty() {
            return false;
        }
        let is_prepare = [
            offset_of!(CanonicalRunHelpers, local_call_prepare),
            offset_of!(CanonicalRunHelpers, external_call_prepare),
            offset_of!(CanonicalRunHelpers, fun_call_prepare),
        ]
        .into_iter()
        .any(|offset| {
            load_from(
                function,
                args[0],
                run,
                offset_of!(CanonicalRunPrefix, helpers) + offset,
            )
        });
        if is_prepare && !covered_prepares.contains(&inst) {
            return false;
        }
    }
    true
}

/// Inventory every call, including detached and unreachable instructions.
/// A `true` result is necessary but explicitly insufficient for admission.
pub(crate) fn audit_completed_calls(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let params = function.dfg.block_params(entry);
    if function.signature.call_conv != CallConv::SystemV
        || function.signature.params != [AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]
        || function.signature.returns != [AbiParam::new(I32)]
        || params.len() != 3
    {
        return false;
    }
    let run = params[0];
    let code = params[1];
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let inst = Inst::from_u32(index);
        let opcode = function.dfg.insts[inst].opcode();
        if !opcode.is_call() {
            continue;
        }
        if function.layout.inst_block(inst).is_none() {
            return false;
        }
        let InstructionData::CallIndirect {
            opcode: Opcode::CallIndirect,
            sig_ref,
            ..
        } = function.dfg.insts[inst]
        else {
            return false;
        };
        let sig = &function.dfg.signatures[sig_ref];
        if sig.call_conv != CallConv::SystemV || sig.returns != [AbiParam::new(I32)] {
            return false;
        }
        let args = function.dfg.inst_args(inst);
        if args.len() < 4
            || function.dfg.resolve_aliases(args[1]) != function.dfg.resolve_aliases(run)
        {
            return false;
        }
        let target_base = offset_of!(CanonicalRunPrefix, target);
        if load_from(
            function,
            args[0],
            run,
            target_base + offset_of!(CanonicalTargetView, entry),
        ) {
            if sig.params != [AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]
                || args.len() != 4
                || !load_from(
                    function,
                    args[2],
                    run,
                    target_base + offset_of!(CanonicalTargetView, code),
                )
                || !load_from(
                    function,
                    args[3],
                    run,
                    target_base + offset_of!(CanonicalTargetView, ordinal),
                )
            {
                return false;
            }
            continue;
        }
        if function.dfg.resolve_aliases(args[2]) != function.dfg.resolve_aliases(code) {
            return false;
        }
        let Some(ordinal) =
            constant(function, args[3]).and_then(|value| usize::try_from(value).ok())
        else {
            return false;
        };
        let Some(source) = sources
            .get(ordinal)
            .filter(|source| source.ordinal as usize == ordinal)
        else {
            return false;
        };
        let Some(offset) = helper_offsets(source.operation)
            .iter()
            .copied()
            .find(|offset| {
                load_from(
                    function,
                    args[0],
                    run,
                    offset_of!(CanonicalRunPrefix, helpers) + offset,
                )
            })
        else {
            return false;
        };
        let Some(operands) = helper_operands(source.operation, offset) else {
            return false;
        };
        if args.len() != 4 + operands.len()
            || sig.params.len() != 3 + operands.len()
            || sig.params[..3] != [AbiParam::new(I64), AbiParam::new(I64), AbiParam::new(I32)]
        {
            return false;
        }
        for (index, (value, ty)) in operands.into_iter().enumerate() {
            if sig.params[3 + index] != AbiParam::new(ty)
                || constant(function, args[4 + index]) != Some(value)
            {
                return false;
            }
        }
    }
    true
}

/// Close the emitted CFG around original sources and the audited helper
/// templates. This does not qualify runtime helper semantics or artifact bytes.
pub(crate) fn audit_closed_control(function: &Function, sources: &[CanonicalRunSource]) -> bool {
    let Some(entry) = function.layout.entry_block() else {
        return false;
    };
    let params = function.dfg.block_params(entry);
    if params.len() != 3 {
        return false;
    }
    let (run, selector) = (params[0], params[2]);
    let cfg = ControlFlowGraph::with_function(function);
    let mut source_blocks = vec![None; sources.len()];
    for block in function.layout.blocks() {
        for inst in function.layout.block_insts(block) {
            if let InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } = function.dfg.insts[inst]
            {
                if function.dfg.resolve_aliases(args[1]) == function.dfg.resolve_aliases(run)
                    && i32::from(offset) == offset_of!(CanonicalRunPrefix, source_ordinal) as i32
                {
                    let Some(index) =
                        constant(function, args[0]).and_then(|n| usize::try_from(n).ok())
                    else {
                        return false;
                    };
                    let Some(slot) = source_blocks.get_mut(index) else {
                        return false;
                    };
                    if slot.replace(block).is_some() {
                        return false;
                    }
                }
            }
        }
    }
    if source_blocks.iter().any(Option::is_none)
        || source_blocks
            .iter()
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>()
            .len()
            != sources.len()
    {
        return false;
    }
    let mut dispatch = entry;
    let mut dispatch_seen = BTreeSet::new();
    for (index, source_block) in source_blocks.iter().enumerate() {
        if !dispatch_seen.insert(dispatch) {
            return false;
        }
        let Some(last) = function.layout.last_inst(dispatch) else {
            return false;
        };
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[last] else {
            return false;
        };
        if !compare(function, arg, selector, index as u64, IntCC::Equal)
            || Some(blocks[0].block(&function.dfg.value_lists)) != *source_block
        {
            return false;
        }
        dispatch = blocks[1].block(&function.dfg.value_lists);
    }
    if !dispatch_seen.insert(dispatch)
        || !constant_return(function, dispatch, CanonicalRunOutcome::ProtocolError)
    {
        return false;
    }
    for (index, block) in source_blocks.iter().copied().enumerate() {
        let Some(block) = block else {
            return false;
        };
        if dispatch_seen.contains(&block) {
            return false;
        }
        let source = &sources[index];
        let calls: Vec<_> = function
            .layout
            .block_insts(block)
            .filter(|&inst| function.dfg.insts[inst].opcode().is_call())
            .collect();
        let Some(last) = function.layout.last_inst(block) else {
            return false;
        };
        if constant_return(function, block, CanonicalRunOutcome::BeforeSource) {
            if !calls.is_empty() {
                return false;
            }
            continue;
        }
        if calls.len() != 1 {
            return false;
        }
        let args = function.dfg.inst_args(calls[0]);
        if args.len() < 4 || constant(function, args[3]) != Some(index as u64) {
            return false;
        }
        match source.operation {
            CanonicalRunOperation::Return
            | CanonicalRunOperation::Wait { .. }
            | CanonicalRunOperation::CrossTail { .. }
            | CanonicalRunOperation::ExternalTail { .. } => {
                let Some(&result) = function.dfg.inst_results(calls[0]).first() else {
                    return false;
                };
                let expected_debit = u32::from(matches!(
                    source.operation,
                    CanonicalRunOperation::Return
                        | CanonicalRunOperation::CrossTail { .. }
                        | CanonicalRunOperation::ExternalTail { .. }
                ));
                if source.debit != expected_debit || !return_value(function, block, result) {
                    return false;
                }
            }
            CanonicalRunOperation::LocalCall { .. }
            | CanonicalRunOperation::ExternalCall { .. }
            | CanonicalRunOperation::FunCall { .. }
            | CanonicalRunOperation::LocalTail { .. } => {
                if source.debit != 1 || function.dfg.insts[last].opcode() != Opcode::Brif {
                    return false;
                }
            }
            CanonicalRunOperation::BeforeSource => return false,
            _ => {
                let expected_debit =
                    u32::from(matches!(source.operation, CanonicalRunOperation::Send));
                if source.debit != expected_debit
                    || function.dfg.insts[last].opcode() != Opcode::Brif
                {
                    return false;
                }
            }
        }
    }
    for index in 0..function.dfg.num_insts() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let inst = Inst::from_u32(index);
        let Some(block) = function.layout.inst_block(inst) else {
            return false;
        };
        let opcode = function.dfg.insts[inst].opcode();
        if !matches!(
            opcode,
            Opcode::Iconst
                | Opcode::Load
                | Opcode::Store
                | Opcode::Icmp
                | Opcode::Iadd
                | Opcode::Isub
                | Opcode::Imul
                | Opcode::Band
                | Opcode::Bor
                | Opcode::Bxor
                | Opcode::Smulhi
                | Opcode::Sshr
                | Opcode::Brif
                | Opcode::Jump
                | Opcode::Return
                | Opcode::CallIndirect
        ) {
            return false;
        }
        if opcode != Opcode::CallIndirect {
            continue;
        }
        let args = function.dfg.inst_args(inst);
        if args.len() < 4 {
            return false;
        }
        if load_from(
            function,
            args[0],
            run,
            offset_of!(CanonicalRunPrefix, target) + offset_of!(CanonicalTargetView, entry),
        ) || load_from(
            function,
            args[0],
            run,
            offset_of!(CanonicalRunPrefix, helpers)
                + offset_of!(CanonicalRunHelpers, scalar_publish),
        ) {
            continue;
        }
        let Some(source) = constant(function, args[3]).and_then(|n| usize::try_from(n).ok()) else {
            return false;
        };
        if source_blocks.get(source).copied().flatten() != Some(block) {
            return false;
        }
    }
    // Detached and unreachable blocks cannot hide calls, stores or returns.
    let mut pending = vec![entry];
    let mut visited = BTreeSet::new();
    while let Some(block) = pending.pop() {
        if visited.insert(block) {
            pending.extend(cfg.succ_iter(block));
        }
    }
    visited.len() == function.layout.blocks().count()
}

/// Completed-function audit tied to the exact CLIF stencil and source plan.
/// Object inspection and runtime qualification are still separate authorities.
pub(crate) struct VerifiedCanonicalRunClif {
    stencil: dreamvm_native_code::Fingerprint,
    source: dreamvm_native_code::Fingerprint,
}

struct StencilDigest(sha2::Sha256);
impl std::hash::Hasher for StencilDigest {
    fn write(&mut self, bytes: &[u8]) {
        use sha2::Digest;
        self.0.update(bytes);
    }
    fn finish(&self) -> u64 {
        use sha2::Digest;
        u64::from_le_bytes(
            self.0.clone().finalize()[..8]
                .try_into()
                .expect("digest width"),
        )
    }
}

fn stencil_digest(function: &Function) -> dreamvm_native_code::Fingerprint {
    use sha2::Digest;
    use std::hash::{Hash, Hasher};
    let mut digest = StencilDigest(sha2::Sha256::new());
    function.stencil.hash(&mut digest);
    for (_, name) in function.params.user_named_funcs().iter() {
        digest.write(&name.namespace.to_le_bytes());
        digest.write(&name.index.to_le_bytes());
    }
    dreamvm_native_code::Fingerprint::new(digest.0.finalize().into())
}

impl VerifiedCanonicalRunClif {
    pub(crate) fn matches(
        &self,
        function: &Function,
        source: dreamvm_native_code::Fingerprint,
    ) -> bool {
        self.stencil == stencil_digest(function) && self.source == source
    }
}

/// Audit the completed function against an independently reconstructed source
/// snapshot. This grants no text or call authority and is meaningful only for
/// the exact stencil and source digest.
pub(crate) fn verify_completed_canonical_run(
    function: &Function,
    plan: &dreamvm_native_statepoint::TransactionPlan,
    sources: &[CanonicalRunSource],
    expected_source: dreamvm_native_code::Fingerprint,
) -> Option<VerifiedCanonicalRunClif> {
    if super::canonical_run_control::source_fingerprint(plan, sources) != expected_source
        || !audit_completed_calls(function, sources)
        || !audit_completed_memory(function)
        || !audit_source_receipts(function, sources)
        || !audit_scalar_inputs(function, sources)
        || !audit_scalar_flow(function, sources)
        || !audit_helper_outcomes(function, sources)
        || !audit_child_transfers(function, sources)
        || !audit_tail_transfers(function, sources)
        || !audit_closed_control(function, sources)
    {
        return None;
    }
    Some(VerifiedCanonicalRunClif {
        stencil: stencil_digest(function),
        source: expected_source,
    })
}

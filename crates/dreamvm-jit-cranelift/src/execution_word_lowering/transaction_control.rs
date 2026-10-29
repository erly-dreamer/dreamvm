//! Source-bound authored costs and control certificates for transactions.
//!
//! The plan owns source and control facts. This consumer seals each bound
//! instruction's canonical authored cost before code generation. The original
//! Dispatcher still selects the actual dynamic debit at effect frontiers.

use dreamvm_bif_erlang::{BifTable, SelectedSmallArithmeticOperator};
use dreamvm_interp::StandardCost;
use dreamvm_ir::DreamModule;
use dreamvm_native_statepoint::{TransactionPlan, TransactionPlanRejection};

pub(crate) struct TransactionReturnCertificate {
    path: dreamvm_native_statepoint::TransactionReturnPath,
    kinds: Box<[Option<dreamvm_native_statepoint::TransactionSiteKind>]>,
}

pub(crate) struct TransactionSourceCosts {
    debits: Box<[u32]>,
    arithmetic: Box<[Option<SelectedSmallArithmeticOperator>]>,
    scalar: Box<[Option<dreamvm_native_statepoint::TransactionScalarInterval>]>,
    jumps: Box<[Option<u32>]>,
    return_paths: Vec<TransactionReturnCertificate>,
    conditional_catch_end: Box<[bool]>,
}

impl TransactionSourceCosts {
    pub(crate) fn join(
        module: &DreamModule,
        plan: &TransactionPlan,
        bif_table: &BifTable,
        max_metadata_bytes: u64,
    ) -> Result<Self, TransactionPlanRejection> {
        let calls = plan
            .sites()
            .iter()
            .filter(|site| {
                matches!(
                    site.kind,
                    dreamvm_native_statepoint::TransactionSiteKind::Frontier(
                        dreamvm_native_statepoint::TransactionFrontier::Call
                            | dreamvm_native_statepoint::TransactionFrontier::CallExt
                            | dreamvm_native_statepoint::TransactionFrontier::CallFun
                            | dreamvm_native_statepoint::TransactionFrontier::CallFun2
                    )
                )
            })
            .count();
        let per_site =
            core::mem::size_of::<Option<dreamvm_native_statepoint::InitializedIntegerWords>>()
                .checked_add(core::mem::size_of::<
                    Option<dreamvm_native_statepoint::TransactionSiteKind>,
                >())
                .ok_or(TransactionPlanRejection::Storage)?;
        let prospective = plan
            .sites()
            .len()
            .checked_mul(calls)
            .and_then(|cells| cells.checked_mul(per_site))
            .and_then(|bytes| {
                bytes.checked_add(
                    calls.checked_mul(core::mem::size_of::<TransactionReturnCertificate>())?,
                )
            })
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(TransactionPlanRejection::Storage)?;
        if prospective > max_metadata_bytes {
            return Err(TransactionPlanRejection::Storage);
        }
        let binding = plan
            .execution()
            .bind(module)
            .map_err(|_| TransactionPlanRejection::Semantic)?;
        let mut debits = Vec::new();
        debits
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| TransactionPlanRejection::Storage)?;
        let mut arithmetic = Vec::new();
        arithmetic
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| TransactionPlanRejection::Storage)?;
        let mut scalar = Vec::new();
        let mut jumps = Vec::new();
        let mut return_paths = Vec::new();
        return_paths
            .try_reserve_exact(calls)
            .map_err(|_| TransactionPlanRejection::Storage)?;
        scalar
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| TransactionPlanRejection::Storage)?;
        jumps
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| TransactionPlanRejection::Storage)?;
        let mut return_work = dreamvm_native_statepoint::TRANSACTION_RETURN_PATH_WORK_LIMIT;
        for (ordinal, site) in plan.sites().iter().enumerate() {
            let instruction = binding
                .resolve_instruction(site.source)
                .ok_or(TransactionPlanRejection::Semantic)?;
            if site.source_steps != 1 {
                return Err(TransactionPlanRejection::Semantic);
            }
            debits.push(StandardCost::cost(instruction));
            let selected = match instruction {
                dreamvm_ir::Instruction::Bif2 { bif, .. }
                | dreamvm_ir::Instruction::GcBif2 { bif, .. } => {
                    bif_table.selected_small_arithmetic_operator(*bif)
                }
                _ => None,
            };
            arithmetic.push(selected);
            let interval = selected
                .filter(|operator| {
                    !matches!(
                        operator,
                        SelectedSmallArithmeticOperator::Divide
                            | SelectedSmallArithmeticOperator::Remainder
                    )
                })
                .and_then(|_| plan.scalar_interval(&binding, ordinal as u32))
                .filter(|interval| plan.sites().get(interval.successors().1 as usize).is_some());
            scalar.push(interval);
            let target = if site.kind == dreamvm_native_statepoint::TransactionSiteKind::Control
                && StandardCost::cost(instruction) == 0
                && matches!(instruction, dreamvm_ir::Instruction::Jump { .. })
            {
                let mut edges = plan.successors(ordinal as u32);
                match (edges.next(), edges.next()) {
                    (Some(edge), None)
                        if matches!(edge.action.kind, dreamvm_ir::ControlFlowEdgeKind::Jump) =>
                    {
                        edge.ordinal
                    }
                    _ => None,
                }
            } else {
                None
            };
            jumps.push(target);
            if matches!(
                site.kind,
                dreamvm_native_statepoint::TransactionSiteKind::Frontier(
                    dreamvm_native_statepoint::TransactionFrontier::Call
                        | dreamvm_native_statepoint::TransactionFrontier::CallExt
                        | dreamvm_native_statepoint::TransactionFrontier::CallFun
                        | dreamvm_native_statepoint::TransactionFrontier::CallFun2
                )
            ) {
                match plan.normal_return_path(&binding, ordinal as u32, &mut return_work) {
                    Ok(path) => {
                        let mut kinds = Vec::new();
                        kinds
                            .try_reserve_exact(plan.sites().len())
                            .map_err(|_| TransactionPlanRejection::Storage)?;
                        for candidate in 0..plan.sites().len() {
                            kinds.push(path.site_kind(plan, &binding, candidate as u32));
                        }
                        return_paths.push(TransactionReturnCertificate {
                            path,
                            kinds: kinds.into_boxed_slice(),
                        });
                    }
                    Err(TransactionPlanRejection::Storage) => {
                        return Err(TransactionPlanRejection::Storage);
                    }
                    Err(error) if return_work == 0 => return Err(error),
                    Err(_) => {}
                }
            }
        }
        let mut conditional_catch_end = Vec::new();
        conditional_catch_end
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| TransactionPlanRejection::Storage)?;
        for ordinal in 0..plan.sites().len() {
            conditional_catch_end.push(return_paths.iter().any(|path| {
                path.kinds[ordinal]
                    == Some(dreamvm_native_statepoint::TransactionSiteKind::ConditionalCatchEnd)
            }));
        }
        Ok(Self {
            debits: debits.into_boxed_slice(),
            arithmetic: arithmetic.into_boxed_slice(),
            scalar: scalar.into_boxed_slice(),
            jumps: jumps.into_boxed_slice(),
            return_paths,
            conditional_catch_end: conditional_catch_end.into_boxed_slice(),
        })
    }

    pub(crate) fn retained_heap_bytes(&self) -> Option<u64> {
        let debits = self.debits.len().checked_mul(core::mem::size_of::<u32>())?;
        let arithmetic = self
            .arithmetic
            .len()
            .checked_mul(core::mem::size_of::<Option<SelectedSmallArithmeticOperator>>())?;
        let scalar = self.scalar.len().checked_mul(core::mem::size_of::<
            Option<dreamvm_native_statepoint::TransactionScalarInterval>,
        >())?;
        let jumps = self
            .jumps
            .len()
            .checked_mul(core::mem::size_of::<Option<u32>>())?;
        let paths = self
            .return_paths
            .capacity()
            .checked_mul(core::mem::size_of::<TransactionReturnCertificate>())?;
        let local = debits
            .checked_add(arithmetic)?
            .checked_add(scalar)?
            .checked_add(jumps)?
            .checked_add(paths)?
            .checked_add(self.conditional_catch_end.len())?;
        self.return_paths
            .iter()
            .try_fold(u64::try_from(local).ok()?, |bytes, certificate| {
                let kinds = certificate.kinds.len().checked_mul(core::mem::size_of::<
                    Option<dreamvm_native_statepoint::TransactionSiteKind>,
                >())?;
                bytes
                    .checked_add(certificate.path.retained_heap_bytes()?)?
                    .checked_add(u64::try_from(kinds).ok()?)
            })
    }

    pub(crate) fn fingerprint(&self, plan: &TransactionPlan) -> dreamvm_native_code::Fingerprint {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"DREAM.scoped-transaction.source-and-cost.v1\0");
        digest.update(plan.fingerprint());
        digest.update((self.debits.len() as u64).to_le_bytes());
        for debit in &self.debits {
            digest.update(debit.to_le_bytes());
        }
        for operation in &self.arithmetic {
            use SelectedSmallArithmeticOperator as Op;
            let tag: u8 = match operation {
                None => 0,
                Some(Op::Add) => 1,
                Some(Op::Subtract) => 2,
                Some(Op::Multiply) => 3,
                Some(Op::Divide) => 4,
                Some(Op::Remainder) => 5,
                Some(Op::BitAnd) => 6,
                Some(Op::BitOr) => 7,
                Some(Op::BitXor) => 8,
            };
            digest.update([tag]);
        }
        digest.update((self.return_paths.len() as u64).to_le_bytes());
        for certificate in &self.return_paths {
            use dreamvm_native_statepoint::TransactionSiteKind as Kind;
            digest.update(certificate.path.fingerprint());
            digest.update((certificate.kinds.len() as u64).to_le_bytes());
            for kind in &certificate.kinds {
                let (tag, frontier) = match kind {
                    None => (0u8, 0u16),
                    Some(Kind::PureTransfer) => (1, 0),
                    Some(Kind::Control) => (2, 0),
                    Some(Kind::ArithmeticCandidate) => (3, 0),
                    Some(Kind::Frontier(frontier)) => (4, *frontier as u16),
                    Some(Kind::ConditionalCatchEnd) => (5, 0),
                    Some(Kind::ColdExit) => (6, 0),
                };
                digest.update([tag]);
                digest.update(frontier.to_le_bytes());
            }
        }
        dreamvm_native_code::Fingerprint::new(digest.finalize().into())
    }

    pub(crate) fn arithmetic(&self, ordinal: u32) -> Option<SelectedSmallArithmeticOperator> {
        self.arithmetic.get(ordinal as usize).copied().flatten()
    }

    pub(crate) fn scalar_certificates(
        &self,
    ) -> &[Option<dreamvm_native_statepoint::TransactionScalarInterval>] {
        &self.scalar
    }

    pub(crate) fn conditional_catch_end(&self, ordinal: u32) -> bool {
        self.conditional_catch_end
            .get(ordinal as usize)
            .copied()
            .unwrap_or(false)
    }

    pub(crate) fn return_certificate(
        &self,
        call: u32,
    ) -> Option<(
        &dreamvm_native_statepoint::TransactionReturnPath,
        &[Option<dreamvm_native_statepoint::TransactionSiteKind>],
    )> {
        let index = self
            .return_paths
            .binary_search_by_key(&call, |certificate| certificate.path.endpoints().0)
            .ok()?;
        let certificate = self.return_paths.get(index)?;
        Some((&certificate.path, &certificate.kinds))
    }

    pub(crate) fn debit(&self, ordinal: u32) -> Option<u32> {
        self.debits.get(ordinal as usize).copied()
    }
}

struct TransactionJumpReceipt {
    ordinal: u32,
    loads: [cranelift_codegen::ir::Value; 4],
    maximum: cranelift_codegen::ir::Value,
    is_maximum: cranelift_codegen::ir::Value,
    incremented: cranelift_codegen::ir::Value,
    next_steps: cranelift_codegen::ir::Value,
    at_cap: cranelift_codegen::ir::Value,
    under_pressure: cranelift_codegen::ir::Value,
    either_stop: cranelift_codegen::ir::Value,
    can_preempt: cranelift_codegen::ir::Value,
    stop: cranelift_codegen::ir::Value,
    branch: cranelift_codegen::ir::Inst,
    execute: cranelift_codegen::ir::Block,
    step_store: cranelift_codegen::ir::Inst,
    jump: cranelift_codegen::ir::Inst,
}

struct TransactionScalarReceipt {
    ordinal: u32,
    source_clear: cranelift_codegen::ir::Inst,
    prepare_input_clear: cranelift_codegen::ir::Inst,
    prepare_result_clear: cranelift_codegen::ir::Inst,
    publish_input_clear: cranelift_codegen::ir::Inst,
    ready: cranelift_codegen::ir::Value,
    ready_branch: cranelift_codegen::ir::Inst,
    prepared: cranelift_codegen::ir::Block,
    prepare: cranelift_codegen::ir::Block,
    phase_store: cranelift_codegen::ir::Inst,
    prepare_call: cranelift_codegen::ir::Inst,
    prepared_branch: cranelift_codegen::ir::Inst,
    escaped: cranelift_codegen::ir::Block,
    escape_branch: cranelift_codegen::ir::Inst,
    return_block: cranelift_codegen::ir::Block,
    return_inst: cranelift_codegen::ir::Inst,
    prepared_check: cranelift_codegen::ir::Value,
    check_branch: cranelift_codegen::ir::Inst,
    calculate: cranelift_codegen::ir::Block,
    left: cranelift_codegen::ir::Value,
    right: cranelift_codegen::ir::Value,
    result: cranelift_codegen::ir::Value,
    biased: cranelift_codegen::ir::Value,
    range_fits: cranelift_codegen::ir::Value,
    multiply_fits: Option<(
        cranelift_codegen::ir::Value,
        cranelift_codegen::ir::Value,
        cranelift_codegen::ir::Value,
    )>,
    fits: cranelift_codegen::ir::Value,
    branch: cranelift_codegen::ir::Inst,
    publish: cranelift_codegen::ir::Block,
    result_store: cranelift_codegen::ir::Inst,
    mask_store: cranelift_codegen::ir::Inst,
}

struct TransactionOutcomeReceipt {
    source: u32,
    phase_store: cranelift_codegen::ir::Inst,
    prefix_clear: Option<cranelift_codegen::ir::Inst>,
    completed_clear: Option<cranelift_codegen::ir::Inst>,
    call: cranelift_codegen::ir::Inst,
    completed: cranelift_codegen::ir::Block,
    escaped: cranelift_codegen::ir::Block,
    completion_branch: cranelift_codegen::ir::Inst,
    escape_branch: cranelift_codegen::ir::Inst,
    return_block: cranelift_codegen::ir::Block,
    return_inst: cranelift_codegen::ir::Inst,
    successor: cranelift_codegen::ir::Value,
    target_branches: Vec<cranelift_codegen::ir::Inst>,
    empty_jump: Option<cranelift_codegen::ir::Inst>,
}

pub(crate) struct TransactionFrontierDraft {
    pub(crate) context: cranelift_codegen::Context,
    calls: Vec<(u32, cranelift_codegen::ir::Inst)>,
    source_blocks: Vec<cranelift_codegen::ir::Block>,
    source_stores: Vec<cranelift_codegen::ir::Inst>,
    entry_branches: Vec<cranelift_codegen::ir::Inst>,
    jumps: Vec<TransactionJumpReceipt>,
    scalars: Vec<TransactionScalarReceipt>,
    outcomes: Vec<TransactionOutcomeReceipt>,
    invalid: cranelift_codegen::ir::Block,
    deopt: cranelift_codegen::ir::Block,
    thunk: cranelift_codegen::ir::FuncRef,
}

impl TransactionFrontierDraft {
    #[cfg(test)]
    pub(crate) fn test_corrupt_first_scalar_result_store(&mut self) {
        use cranelift_codegen::ir::InstructionData;
        let receipt = self.scalars.first().expect("fixture has an emitted scalar");
        let InstructionData::Store { offset, .. } =
            &mut self.context.func.dfg.insts[receipt.result_store]
        else {
            panic!("scalar result is a store");
        };
        *offset = (i32::from(*offset) + 8).into();
    }

    #[cfg(test)]
    pub(crate) fn test_corrupt_projection_terminal(&mut self, source: u32) {
        use cranelift_codegen::ir::{InstructionData, ValueDef};
        let receipt = self
            .outcomes
            .iter()
            .find(|receipt| receipt.source == source)
            .expect("the projection source has an outcome");
        let branch = *receipt
            .target_branches
            .last()
            .expect("projection terminal branch");
        let InstructionData::Brif { arg, .. } = self.context.func.dfg.insts[branch] else {
            panic!("projection terminal uses a branch")
        };
        let ValueDef::Result(compare, _) = self.context.func.dfg.value_def(arg) else {
            panic!("projection terminal is compared")
        };
        let target = self.context.func.dfg.inst_args(compare)[1];
        let ValueDef::Result(constant, _) = self.context.func.dfg.value_def(target) else {
            panic!("projection terminal has a constant")
        };
        let InstructionData::UnaryImm { imm, .. } = &mut self.context.func.dfg.insts[constant]
        else {
            panic!("projection terminal is an immediate")
        };
        *imm = (imm.bits() + 1).into();
    }

    /// Verify every emitted call is the exact direct edge to the local thunk.
    pub(crate) fn verify_calls(
        &self,
        plan: &TransactionPlan,
        costs: &TransactionSourceCosts,
    ) -> Result<(), TransactionPlanRejection> {
        use cranelift_codegen::ir::{
            AbiParam, InstructionData, Opcode, ValueDef,
            types::{I32, I64},
        };
        use cranelift_codegen::isa::CallConv;
        use dreamvm_native_statepoint::TransactionSiteKind;
        let function = &self.context.func;
        let entry = function
            .layout
            .entry_block()
            .ok_or(TransactionPlanRejection::Semantic)?;
        let parameters = function.dfg.block_params(entry);
        if parameters.len() != 5 || function.signature.call_conv != CallConv::SystemV {
            return Err(TransactionPlanRejection::Semantic);
        }
        use super::transaction_entry_adapter::TransactionFramePrefix;
        use core::mem::offset_of;
        use cranelift_codegen::ir::condcodes::IntCC;
        type Frame = TransactionFramePrefix<'static, 'static, 'static, 'static, 'static, 'static>;
        if self
            .entry_branches
            .first()
            .is_none_or(|branch| function.layout.inst_block(*branch) != Some(entry))
        {
            return Err(TransactionPlanRejection::Semantic);
        }
        if self.source_blocks.len() != plan.sites().len()
            || self.source_stores.len() != plan.sites().len()
            || self.entry_branches.len() != plan.sites().len()
        {
            return Err(TransactionPlanRejection::Semantic);
        }
        let constant = |value| match function.dfg.value_def(value) {
            ValueDef::Result(inst, _) => match function.dfg.insts[inst] {
                InstructionData::UnaryImm {
                    opcode: Opcode::Iconst,
                    imm,
                } => Some(imm.bits()),
                _ => None,
            },
            _ => None,
        };
        for (ordinal, (&block, (&store, &branch))) in self
            .source_blocks
            .iter()
            .zip(self.source_stores.iter().zip(&self.entry_branches))
            .enumerate()
        {
            let InstructionData::Store { args, offset, .. } = function.dfg.insts[store] else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if function.layout.inst_block(store) != Some(block)
                || args[1] != parameters[2]
                || i32::from(offset) != offset_of!(Frame, source_ordinal) as i32
                || constant(args[0]) != Some(ordinal as i64)
                || function
                    .layout
                    .block_insts(block)
                    .take_while(|inst| *inst != store)
                    .any(|inst| function.dfg.insts[inst].opcode() != Opcode::Iconst)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[branch] else {
                return Err(TransactionPlanRejection::Semantic);
            };
            let ValueDef::Result(compare, _) = function.dfg.value_def(*arg) else {
                return Err(TransactionPlanRejection::Semantic);
            };
            let InstructionData::IntCompare {
                cond: IntCC::Equal, ..
            } = function.dfg.insts[compare]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            let next = if ordinal + 1 == self.entry_branches.len() {
                self.invalid
            } else {
                function
                    .layout
                    .inst_block(self.entry_branches[ordinal + 1])
                    .ok_or(TransactionPlanRejection::Semantic)?
            };
            let operands = function.dfg.inst_args(compare);
            if operands.len() != 2
                || operands[0] != parameters[4]
                || constant(operands[1]) != Some(ordinal as i64)
                || blocks[0].block(&function.dfg.value_lists) != block
                || blocks[1].block(&function.dfg.value_lists) != next
            {
                return Err(TransactionPlanRejection::Semantic);
            }
        }
        let expected_jumps = costs.jumps.iter().filter(|target| target.is_some()).count();
        if self.jumps.len() != expected_jumps {
            return Err(TransactionPlanRejection::Semantic);
        }
        for receipt in &self.jumps {
            let target = costs
                .jumps
                .get(receipt.ordinal as usize)
                .copied()
                .flatten()
                .ok_or(TransactionPlanRejection::Semantic)?;
            let source_block = self.source_blocks[receipt.ordinal as usize];
            let value_inst = |value| match function.dfg.value_def(value) {
                ValueDef::Result(inst, _) => Some(inst),
                _ => None,
            };
            let instruction = |value, opcode, args: &[cranelift_codegen::ir::Value]| {
                value_inst(value).is_some_and(|inst| {
                    function.dfg.insts[inst].opcode() == opcode
                        && function.dfg.inst_args(inst) == args
                        && function.layout.inst_block(inst) == Some(source_block)
                })
            };
            let comparison = |value, condition, left, right| {
                value_inst(value).is_some_and(|inst| {
                    matches!(function.dfg.insts[inst],
                    InstructionData::IntCompare { cond, .. } if cond == condition)
                        && function.dfg.inst_args(inst) == [left, right]
                        && function.layout.inst_block(inst) == Some(source_block)
                })
            };
            for (value, offset) in receipt.loads.into_iter().zip([
                offset_of!(Frame, instruction_steps),
                offset_of!(Frame, step_cap),
                offset_of!(Frame, preemptible),
                offset_of!(Frame, allocation_pressure),
            ]) {
                let inst = value_inst(value).ok_or(TransactionPlanRejection::Semantic)?;
                if !matches!(function.dfg.insts[inst], InstructionData::Load { arg, offset: actual, .. }
                    if arg == parameters[2] && i32::from(actual) == offset as i32)
                    || function.dfg.value_type(value) != I32
                    || function.layout.inst_block(inst) != Some(source_block)
                {
                    return Err(TransactionPlanRejection::Semantic);
                }
            }
            let [steps, limit, preemptible, pressure] = receipt.loads;
            let inc_inst =
                value_inst(receipt.incremented).ok_or(TransactionPlanRejection::Semantic)?;
            let inc_args = function.dfg.inst_args(inc_inst);
            let pressure_inst =
                value_inst(receipt.under_pressure).ok_or(TransactionPlanRejection::Semantic)?;
            let pressure_args = function.dfg.inst_args(pressure_inst);
            let preempt_inst =
                value_inst(receipt.can_preempt).ok_or(TransactionPlanRejection::Semantic)?;
            let preempt_args = function.dfg.inst_args(preempt_inst);
            if constant(receipt.maximum) != Some(u32::MAX as i64)
                || !comparison(receipt.is_maximum, IntCC::Equal, steps, receipt.maximum)
                || inc_args.len() != 2
                || inc_args[0] != steps
                || constant(inc_args[1]) != Some(1)
                || !instruction(receipt.incremented, Opcode::Iadd, inc_args)
                || !instruction(
                    receipt.next_steps,
                    Opcode::Select,
                    &[receipt.is_maximum, receipt.maximum, receipt.incremented],
                )
                || !comparison(
                    receipt.at_cap,
                    IntCC::UnsignedGreaterThanOrEqual,
                    receipt.next_steps,
                    limit,
                )
                || pressure_args.len() != 2
                || pressure_args[0] != pressure
                || constant(pressure_args[1]) != Some(0)
                || !comparison(
                    receipt.under_pressure,
                    IntCC::NotEqual,
                    pressure_args[0],
                    pressure_args[1],
                )
                || !instruction(
                    receipt.either_stop,
                    Opcode::Bor,
                    &[receipt.at_cap, receipt.under_pressure],
                )
                || preempt_args.len() != 2
                || preempt_args[0] != preemptible
                || constant(preempt_args[1]) != Some(0)
                || !comparison(
                    receipt.can_preempt,
                    IntCC::NotEqual,
                    preempt_args[0],
                    preempt_args[1],
                )
                || !instruction(
                    receipt.stop,
                    Opcode::Band,
                    &[receipt.either_stop, receipt.can_preempt],
                )
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[receipt.branch]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if *arg != receipt.stop
                || function.layout.inst_block(receipt.branch) != Some(source_block)
                || blocks[0].block(&function.dfg.value_lists) != self.deopt
                || blocks[1].block(&function.dfg.value_lists) != receipt.execute
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Store { args, offset, .. } =
                function.dfg.insts[receipt.step_store]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if args != [receipt.next_steps, parameters[2]]
                || i32::from(offset) != offset_of!(Frame, instruction_steps) as i32
                || function.layout.inst_block(receipt.step_store) != Some(receipt.execute)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Jump { destination, .. } = &function.dfg.insts[receipt.jump]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if function.layout.inst_block(receipt.jump) != Some(receipt.execute)
                || destination.block(&function.dfg.value_lists)
                    != self.source_blocks[target as usize]
                || !function
                    .layout
                    .block_insts(receipt.execute)
                    .take_while(|inst| *inst != receipt.jump)
                    .any(|inst| inst == receipt.step_store)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
        }
        let scalar_count = (0..plan.sites().len())
            .filter(|ordinal| scalar_operator(plan, costs, *ordinal as u32).is_some())
            .count();
        if self.scalars.len() != scalar_count {
            return Err(TransactionPlanRejection::Semantic);
        }
        for receipt in &self.scalars {
            use SelectedSmallArithmeticOperator as Op;
            use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN};
            let (_, operator) = scalar_operator(plan, costs, receipt.ordinal)
                .ok_or(TransactionPlanRejection::Semantic)?;
            let value_inst = |value| match function.dfg.value_def(value) {
                ValueDef::Result(inst, _) => Some(inst),
                _ => None,
            };
            let instruction = |value, opcode, args: &[cranelift_codegen::ir::Value]| {
                value_inst(value).is_some_and(|inst| {
                    function.dfg.insts[inst].opcode() == opcode
                        && function.dfg.inst_args(inst) == args
                        && function.layout.inst_block(inst) == Some(receipt.calculate)
                })
            };
            let comparison = |value, condition, left, right| {
                value_inst(value).is_some_and(|inst| matches!(function.dfg.insts[inst], InstructionData::IntCompare { cond, .. } if cond == condition)
                    && function.dfg.inst_args(inst) == [left, right])
            };
            let source_block = self.source_blocks[receipt.ordinal as usize];
            let clear_store = |inst, offset, block| {
                matches!(function.dfg.insts[inst], InstructionData::Store { args, offset: actual, .. }
                    if args[1] == parameters[2] && constant(args[0]) == Some(0) && i32::from(actual) == offset as i32)
                    && function.layout.inst_block(inst) == Some(block)
            };
            if !clear_store(
                receipt.source_clear,
                offset_of!(Frame, result_mask),
                source_block,
            ) || !clear_store(
                receipt.prepare_input_clear,
                offset_of!(Frame, input_mask),
                receipt.prepare,
            ) || !clear_store(
                receipt.prepare_result_clear,
                offset_of!(Frame, result_mask),
                receipt.prepare,
            ) || !clear_store(
                receipt.publish_input_clear,
                offset_of!(Frame, input_mask),
                receipt.publish,
            ) {
                return Err(TransactionPlanRejection::Semantic);
            }
            let ready_check = |value, block| {
                let Some(and) = value_inst(value) else {
                    return false;
                };
                let args = function.dfg.inst_args(and);
                if function.dfg.insts[and].opcode() != Opcode::Band
                    || args.len() != 2
                    || function.layout.inst_block(and) != Some(block)
                {
                    return false;
                }
                let Some(mask_compare) = value_inst(args[0]) else {
                    return false;
                };
                let Some(source_compare) = value_inst(args[1]) else {
                    return false;
                };
                let mask_args = function.dfg.inst_args(mask_compare);
                let source_args = function.dfg.inst_args(source_compare);
                if mask_args.len() != 2
                    || source_args.len() != 2
                    || constant(mask_args[1]) != Some(3)
                    || constant(source_args[1]) != Some(i64::from(receipt.ordinal))
                    || !comparison(args[0], IntCC::Equal, mask_args[0], mask_args[1])
                    || !comparison(args[1], IntCC::Equal, source_args[0], source_args[1])
                {
                    return false;
                }
                for (value, offset) in [
                    (mask_args[0], offset_of!(Frame, input_mask)),
                    (source_args[0], offset_of!(Frame, prepared_ordinal)),
                ] {
                    let Some(inst) = value_inst(value) else {
                        return false;
                    };
                    if !matches!(function.dfg.insts[inst], InstructionData::Load { arg, offset: actual, .. }
                        if arg == parameters[2] && i32::from(actual) == offset as i32)
                        || function.dfg.value_type(value) != I32
                        || function.layout.inst_block(inst) != Some(block)
                    {
                        return false;
                    }
                }
                true
            };
            let branch_matches = |inst, condition, yes, no, block| {
                matches!(&function.dfg.insts[inst], InstructionData::Brif { blocks, arg, .. }
                    if *arg == condition && blocks[0].block(&function.dfg.value_lists) == yes
                        && blocks[1].block(&function.dfg.value_lists) == no)
                    && function.layout.inst_block(inst) == Some(block)
            };
            let before = |block, earlier, later| {
                function
                    .layout
                    .block_insts(block)
                    .take_while(|inst| *inst != later)
                    .any(|inst| inst == earlier)
            };
            if !before(source_block, receipt.source_clear, receipt.ready_branch)
                || !before(
                    receipt.prepare,
                    receipt.prepare_input_clear,
                    receipt.prepare_call,
                )
                || !before(
                    receipt.prepare,
                    receipt.prepare_result_clear,
                    receipt.prepare_call,
                )
                || !before(
                    receipt.publish,
                    receipt.publish_input_clear,
                    receipt.result_store,
                )
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            if !ready_check(receipt.ready, source_block)
                || !branch_matches(
                    receipt.ready_branch,
                    receipt.ready,
                    receipt.prepared,
                    receipt.prepare,
                    source_block,
                )
                || !ready_check(receipt.prepared_check, receipt.prepared)
                || !branch_matches(
                    receipt.check_branch,
                    receipt.prepared_check,
                    receipt.calculate,
                    self.invalid,
                    receipt.prepared,
                )
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Store { args, offset, .. } =
                function.dfg.insts[receipt.phase_store]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if constant(args[0])
                != Some(dreamvm_native_code::TransactionOperationPhase::PrepareScalar as i64)
                || args[1] != parameters[2]
                || i32::from(offset) != offset_of!(Frame, operation_phase) as i32
                || function.layout.inst_block(receipt.phase_store) != Some(receipt.prepare)
                || function.layout.inst_block(receipt.prepare_call) != Some(receipt.prepare)
                || !before(receipt.prepare, receipt.phase_store, receipt.prepare_call)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let result = function.dfg.first_result(receipt.prepare_call);
            let InstructionData::Brif { blocks, arg, .. } =
                &function.dfg.insts[receipt.prepared_branch]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            let compare_inst = value_inst(*arg).ok_or(TransactionPlanRejection::Semantic)?;
            let compare_args = function.dfg.inst_args(compare_inst);
            if compare_args.len() != 2
                || compare_args[0] != result
                || constant(compare_args[1])
                    != Some(dreamvm_native_code::TransactionOperationResult::Prepared as i64)
                || !comparison(*arg, IntCC::Equal, compare_args[0], compare_args[1])
                || blocks[0].block(&function.dfg.value_lists) != receipt.prepared
                || blocks[1].block(&function.dfg.value_lists) != receipt.escaped
                || function.layout.inst_block(receipt.prepared_branch) != Some(receipt.prepare)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Brif { blocks, arg, .. } =
                &function.dfg.insts[receipt.escape_branch]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            let and = value_inst(*arg).ok_or(TransactionPlanRejection::Semantic)?;
            let checks = function.dfg.inst_args(and);
            if function.dfg.insts[and].opcode() != Opcode::Band || checks.len() != 2 {
                return Err(TransactionPlanRejection::Semantic);
            }
            let low_args = function
                .dfg
                .inst_args(value_inst(checks[0]).ok_or(TransactionPlanRejection::Semantic)?);
            let high_args = function
                .dfg
                .inst_args(value_inst(checks[1]).ok_or(TransactionPlanRejection::Semantic)?);
            if low_args.len() != 2
                || high_args.len() != 2
                || !comparison(
                    checks[0],
                    IntCC::UnsignedGreaterThanOrEqual,
                    result,
                    low_args[1],
                )
                || !comparison(
                    checks[1],
                    IntCC::UnsignedLessThanOrEqual,
                    result,
                    high_args[1],
                )
                || constant(low_args[1])
                    != Some(
                        dreamvm_native_code::TransactionOperationResult::BeforeSourceDeopt as i64,
                    )
                || constant(high_args[1])
                    != Some(dreamvm_native_code::TransactionOperationResult::Panicked as i64)
                || function.layout.inst_block(receipt.escape_branch) != Some(receipt.escaped)
                || blocks[0].block(&function.dfg.value_lists) != receipt.return_block
                || blocks[1].block(&function.dfg.value_lists) != self.invalid
                || function.layout.inst_block(receipt.return_inst) != Some(receipt.return_block)
                || function.dfg.insts[receipt.return_inst].opcode() != Opcode::Return
                || function.dfg.inst_args(receipt.return_inst) != [result]
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            for (value, offset) in [
                (receipt.left, offset_of!(Frame, inputs)),
                (receipt.right, offset_of!(Frame, inputs) + 8),
            ] {
                let inst = value_inst(value).ok_or(TransactionPlanRejection::Semantic)?;
                if !matches!(function.dfg.insts[inst], InstructionData::Load { arg, offset: actual, .. }
                    if arg == parameters[2] && i32::from(actual) == offset as i32)
                    || function.dfg.value_type(value) != I64
                    || function.layout.inst_block(inst) != Some(receipt.calculate)
                {
                    return Err(TransactionPlanRejection::Semantic);
                }
            }
            let opcode = match operator {
                Op::Add => Opcode::Iadd,
                Op::Subtract => Opcode::Isub,
                Op::Multiply => Opcode::Imul,
                Op::BitAnd => Opcode::Band,
                Op::BitOr => Opcode::Bor,
                Op::BitXor => Opcode::Bxor,
                Op::Divide | Op::Remainder => return Err(TransactionPlanRejection::Semantic),
            };
            if !instruction(receipt.result, opcode, &[receipt.left, receipt.right]) {
                return Err(TransactionPlanRejection::Semantic);
            }
            let biased_inst =
                value_inst(receipt.biased).ok_or(TransactionPlanRejection::Semantic)?;
            let biased_args = function.dfg.inst_args(biased_inst);
            let range_inst =
                value_inst(receipt.range_fits).ok_or(TransactionPlanRejection::Semantic)?;
            let range_args = function.dfg.inst_args(range_inst);
            if biased_args.len() != 2
                || biased_args[0] != receipt.result
                || constant(biased_args[1]) != Some(-FIXNUM_MIN)
                || !instruction(receipt.biased, Opcode::Iadd, biased_args)
                || range_args.len() != 2
                || range_args[0] != receipt.biased
                || constant(range_args[1]) != Some(FIXNUM_MAX - FIXNUM_MIN)
                || !comparison(
                    receipt.range_fits,
                    IntCC::UnsignedLessThanOrEqual,
                    range_args[0],
                    range_args[1],
                )
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            match receipt.multiply_fits {
                Some((high, sign, wide_fits)) if operator == Op::Multiply => {
                    let sign_inst = value_inst(sign).ok_or(TransactionPlanRejection::Semantic)?;
                    let sign_args = function.dfg.inst_args(sign_inst);
                    if !instruction(high, Opcode::Smulhi, &[receipt.left, receipt.right])
                        || sign_args.len() != 2
                        || sign_args[0] != receipt.result
                        || constant(sign_args[1]) != Some(63)
                        || !instruction(sign, Opcode::Sshr, sign_args)
                        || !comparison(wide_fits, IntCC::Equal, high, sign)
                        || !instruction(
                            receipt.fits,
                            Opcode::Band,
                            &[receipt.range_fits, wide_fits],
                        )
                    {
                        return Err(TransactionPlanRejection::Semantic);
                    }
                }
                None if operator != Op::Multiply && receipt.fits == receipt.range_fits => {}
                _ => return Err(TransactionPlanRejection::Semantic),
            }
            let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[receipt.branch]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if *arg != receipt.fits
                || function.layout.inst_block(receipt.branch) != Some(receipt.calculate)
                || blocks[0].block(&function.dfg.value_lists) != receipt.publish
                || blocks[1].block(&function.dfg.value_lists) != self.deopt
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Store { args, offset, .. } =
                function.dfg.insts[receipt.result_store]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if args != [receipt.result, parameters[2]]
                || i32::from(offset) != offset_of!(Frame, result) as i32
                || function.layout.inst_block(receipt.result_store) != Some(receipt.publish)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Store { args, offset, .. } =
                function.dfg.insts[receipt.mask_store]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if constant(args[0]) != Some(1)
                || args[1] != parameters[2]
                || i32::from(offset) != offset_of!(Frame, result_mask) as i32
                || function.layout.inst_block(receipt.mask_store) != Some(receipt.publish)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let outcome = self
                .outcomes
                .iter()
                .find(|outcome| outcome.source == receipt.ordinal)
                .ok_or(TransactionPlanRejection::Semantic)?;
            if function.layout.inst_block(outcome.call) != Some(receipt.publish)
                || !before(receipt.publish, receipt.result_store, receipt.mask_store)
                || !before(receipt.publish, receipt.mask_store, outcome.phase_store)
                || !before(receipt.publish, outcome.phase_store, outcome.call)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
        }
        let expected_outcomes = plan.sites().iter().enumerate().filter(|(ordinal, site)| {
            matches!(
                site.kind,
                TransactionSiteKind::Frontier(_) | TransactionSiteKind::ArithmeticCandidate
            ) || pure_successor(plan, *ordinal as u32).is_some()
                || costs.conditional_catch_end(*ordinal as u32)
        });
        if expected_outcomes.clone().count() != self.outcomes.len() {
            return Err(TransactionPlanRejection::Semantic);
        }
        for (receipt, (ordinal, _)) in self.outcomes.iter().zip(expected_outcomes) {
            use dreamvm_native_code::{
                TransactionOperationPhase as Phase, TransactionOperationResult as Outcome,
            };
            if receipt.source as usize != ordinal {
                return Err(TransactionPlanRejection::Semantic);
            }
            // Reconstruct the legal completion set from the original source,
            // independently of the producer's emitted target list.
            let verified_targets = |frontier| {
                let mut targets: Vec<u32> = plan
                    .successors(frontier)
                    .filter_map(|edge| edge.ordinal)
                    .collect();
                if let Some(terminal) = dreamvm_interp::TRANSACTION_ADVANCES_ADJACENT_PROJECTIONS
                    .then(|| plan.adjacent_tuple_projection_terminal(frontier))
                    .flatten()
                    .filter(|terminal| !targets.contains(terminal))
                {
                    targets.push(terminal);
                }
                targets
            };
            let scalar = scalar_operator(plan, costs, receipt.source);
            let pure = pure_successor(plan, receipt.source);
            let (phase, targets): (Phase, Vec<u32>) = if let Some((interval, _)) = scalar {
                let (_, end) = interval.successors();
                match fused_frontier(plan, interval) {
                    Some(frontier) => (Phase::ExecuteFrontier, verified_targets(frontier)),
                    None => (Phase::PublishPrefix, vec![end]),
                }
            } else if let Some(end) = pure {
                match frontier_at(plan, end) {
                    Some(frontier) => (Phase::ExecuteFrontier, verified_targets(frontier)),
                    None => (Phase::PublishPrefix, vec![end]),
                }
            } else {
                (Phase::ExecuteFrontier, verified_targets(receipt.source))
            };
            let expected_call = if let Some((interval, _)) = scalar {
                fused_frontier(plan, interval).unwrap_or(receipt.source)
            } else {
                pure.and_then(|end| frontier_at(plan, end))
                    .unwrap_or(receipt.source)
            };
            if !self
                .calls
                .iter()
                .any(|(ordinal, call)| *ordinal == expected_call && *call == receipt.call)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let call_block = function
                .layout
                .inst_block(receipt.call)
                .ok_or(TransactionPlanRejection::Semantic)?;
            let InstructionData::Store { args, offset, .. } =
                function.dfg.insts[receipt.phase_store]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if constant(args[0]) != Some(phase as i64)
                || args[1] != parameters[2]
                || i32::from(offset) != offset_of!(Frame, operation_phase) as i32
                || function.layout.inst_block(receipt.phase_store) != Some(call_block)
                || !function
                    .layout
                    .block_insts(call_block)
                    .take_while(|inst| *inst != receipt.call)
                    .any(|inst| inst == receipt.phase_store)
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let value_inst = |value| match function.dfg.value_def(value) {
                ValueDef::Result(inst, _) => Some(inst),
                _ => None,
            };
            let compare_const = |value, condition, left, expected| {
                value_inst(value).is_some_and(|inst| matches!(function.dfg.insts[inst], InstructionData::IntCompare { cond, .. } if cond == condition)
                    && { let args = function.dfg.inst_args(inst); args.len() == 2 && args[0] == left && constant(args[1]) == Some(expected) })
            };
            let result = function.dfg.first_result(receipt.call);
            let InstructionData::Brif { blocks, arg, .. } =
                &function.dfg.insts[receipt.completion_branch]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if !compare_const(*arg, IntCC::Equal, result, Outcome::Completed as i64)
                || function.layout.inst_block(receipt.completion_branch) != Some(call_block)
                || blocks[0].block(&function.dfg.value_lists) != receipt.completed
                || blocks[1].block(&function.dfg.value_lists) != receipt.escaped
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Brif { blocks, arg, .. } =
                &function.dfg.insts[receipt.escape_branch]
            else {
                return Err(TransactionPlanRejection::Semantic);
            };
            let and = value_inst(*arg).ok_or(TransactionPlanRejection::Semantic)?;
            let checks = function.dfg.inst_args(and);
            if function.dfg.insts[and].opcode() != Opcode::Band
                || checks.len() != 2
                || !compare_const(
                    checks[0],
                    IntCC::UnsignedGreaterThanOrEqual,
                    result,
                    Outcome::BeforeSourceDeopt as i64,
                )
                || !compare_const(
                    checks[1],
                    IntCC::UnsignedLessThanOrEqual,
                    result,
                    Outcome::Panicked as i64,
                )
                || function.layout.inst_block(receipt.escape_branch) != Some(receipt.escaped)
                || blocks[0].block(&function.dfg.value_lists) != receipt.return_block
                || blocks[1].block(&function.dfg.value_lists) != self.invalid
                || function.layout.inst_block(receipt.return_inst) != Some(receipt.return_block)
                || function.dfg.insts[receipt.return_inst].opcode() != Opcode::Return
                || function.dfg.inst_args(receipt.return_inst) != [result]
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let clear_store = |inst, block| {
                matches!(function.dfg.insts[inst], InstructionData::Store { args, offset, .. }
                if args[1] == parameters[2] && constant(args[0]) == Some(0) && i32::from(offset) == offset_of!(Frame, result_mask) as i32)
                    && function.layout.inst_block(inst) == Some(block)
            };
            match (scalar.is_some(), receipt.completed_clear) {
                (true, Some(inst))
                    if clear_store(inst, receipt.completed)
                        && function
                            .layout
                            .block_insts(receipt.completed)
                            .take_while(|item| Some(*item) != value_inst(receipt.successor))
                            .any(|item| item == inst) => {}
                (false, None) => {}
                _ => return Err(TransactionPlanRejection::Semantic),
            }
            match (pure.is_some(), receipt.prefix_clear) {
                (true, Some(inst))
                    if clear_store(inst, self.source_blocks[ordinal])
                        && function
                            .layout
                            .block_insts(self.source_blocks[ordinal])
                            .take_while(|item| *item != receipt.call)
                            .any(|item| item == inst) => {}
                (false, None) => {}
                _ => return Err(TransactionPlanRejection::Semantic),
            }
            let load = value_inst(receipt.successor).ok_or(TransactionPlanRejection::Semantic)?;
            if !matches!(function.dfg.insts[load], InstructionData::Load { arg, offset, .. }
                if arg == parameters[2] && i32::from(offset) == offset_of!(Frame, source_ordinal) as i32)
                || function.layout.inst_block(load) != Some(receipt.completed)
                || receipt.target_branches.len() != targets.len()
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            for (index, (&branch, &target)) in
                receipt.target_branches.iter().zip(&targets).enumerate()
            {
                let InstructionData::Brif { blocks, arg, .. } = &function.dfg.insts[branch] else {
                    return Err(TransactionPlanRejection::Semantic);
                };
                let next = if index + 1 == targets.len() {
                    self.invalid
                } else {
                    function
                        .layout
                        .inst_block(receipt.target_branches[index + 1])
                        .ok_or(TransactionPlanRejection::Semantic)?
                };
                if !compare_const(*arg, IntCC::Equal, receipt.successor, i64::from(target))
                    || blocks[0].block(&function.dfg.value_lists)
                        != self.source_blocks[target as usize]
                    || blocks[1].block(&function.dfg.value_lists) != next
                    || (index == 0 && function.layout.inst_block(branch) != Some(receipt.completed))
                {
                    return Err(TransactionPlanRejection::Semantic);
                }
            }
            match (targets.is_empty(), receipt.empty_jump) {
                (true, Some(jump)) => {
                    let InstructionData::Jump { destination, .. } = &function.dfg.insts[jump]
                    else {
                        return Err(TransactionPlanRejection::Semantic);
                    };
                    if function.layout.inst_block(jump) != Some(receipt.completed)
                        || destination.block(&function.dfg.value_lists) != self.invalid
                    {
                        return Err(TransactionPlanRejection::Semantic);
                    }
                }
                (false, None) => {}
                _ => return Err(TransactionPlanRejection::Semantic),
            }
        }
        // Generated code accesses only the fixed scalar frame exchange. Every
        // store is owned by a verified source, poll, phase or scalar receipt.
        for block in function.layout.blocks() {
            for inst in function.layout.block_insts(block) {
                let opcode = function.dfg.insts[inst].opcode();
                if !matches!(
                    opcode,
                    Opcode::Iconst
                        | Opcode::Load
                        | Opcode::Store
                        | Opcode::Icmp
                        | Opcode::Band
                        | Opcode::Bor
                        | Opcode::Bxor
                        | Opcode::Select
                        | Opcode::Iadd
                        | Opcode::Isub
                        | Opcode::Imul
                        | Opcode::Smulhi
                        | Opcode::Sshr
                        | Opcode::Brif
                        | Opcode::Jump
                        | Opcode::Return
                        | Opcode::Call
                ) {
                    return Err(TransactionPlanRejection::Semantic);
                }
                if opcode == Opcode::Brif {
                    let known = self.entry_branches.contains(&inst)
                        || self.jumps.iter().any(|receipt| receipt.branch == inst)
                        || self.scalars.iter().any(|receipt| {
                            [
                                receipt.ready_branch,
                                receipt.prepared_branch,
                                receipt.escape_branch,
                                receipt.check_branch,
                                receipt.branch,
                            ]
                            .contains(&inst)
                        })
                        || self.outcomes.iter().any(|receipt| {
                            receipt.completion_branch == inst
                                || receipt.escape_branch == inst
                                || receipt.target_branches.contains(&inst)
                        });
                    if !known {
                        return Err(TransactionPlanRejection::Semantic);
                    }
                } else if opcode == Opcode::Jump {
                    let known = self.jumps.iter().any(|receipt| receipt.jump == inst)
                        || self
                            .outcomes
                            .iter()
                            .any(|receipt| receipt.empty_jump == Some(inst));
                    if !known {
                        let source = self
                            .source_blocks
                            .iter()
                            .position(|source| *source == block);
                        let InstructionData::Jump { destination, .. } = &function.dfg.insts[inst]
                        else {
                            return Err(TransactionPlanRejection::Semantic);
                        };
                        if source.is_none_or(|source| {
                            self.jumps
                                .iter()
                                .any(|receipt| receipt.ordinal as usize == source)
                                || self
                                    .outcomes
                                    .iter()
                                    .any(|receipt| receipt.source as usize == source)
                        }) || destination.block(&function.dfg.value_lists) != self.deopt
                        {
                            return Err(TransactionPlanRejection::Semantic);
                        }
                    }
                } else if opcode == Opcode::Return {
                    let known = self
                        .scalars
                        .iter()
                        .any(|receipt| receipt.return_inst == inst)
                        || self
                            .outcomes
                            .iter()
                            .any(|receipt| receipt.return_inst == inst);
                    if !known {
                        let expected = if block == self.deopt {
                            Some(
                                dreamvm_native_code::TransactionOperationResult::BeforeSourceDeopt
                                    as i64,
                            )
                        } else if block == self.invalid {
                            Some(u32::MAX as i64)
                        } else {
                            None
                        };
                        let args = function.dfg.inst_args(inst);
                        if args.len() != 1 || expected.is_none() || constant(args[0]) != expected {
                            return Err(TransactionPlanRejection::Semantic);
                        }
                    }
                }
                match function.dfg.insts[inst] {
                    InstructionData::Load { arg, offset, .. } => {
                        let offset = i32::from(offset);
                        let scalar64 = [
                            offset_of!(Frame, inputs) as i32,
                            (offset_of!(Frame, inputs) + 8) as i32,
                        ]
                        .contains(&offset);
                        let scalar32 = [
                            offset_of!(Frame, source_ordinal) as i32,
                            offset_of!(Frame, input_mask) as i32,
                            offset_of!(Frame, prepared_ordinal) as i32,
                            offset_of!(Frame, instruction_steps) as i32,
                            offset_of!(Frame, step_cap) as i32,
                            offset_of!(Frame, preemptible) as i32,
                            offset_of!(Frame, allocation_pressure) as i32,
                        ]
                        .contains(&offset);
                        let ty = function.dfg.value_type(function.dfg.first_result(inst));
                        if arg != parameters[2]
                            || !((scalar64 && ty == I64) || (scalar32 && ty == I32))
                        {
                            return Err(TransactionPlanRejection::Semantic);
                        }
                    }
                    InstructionData::Store { args, offset, .. } => {
                        let offset = i32::from(offset);
                        if args[1] != parameters[2] {
                            return Err(TransactionPlanRejection::Semantic);
                        }
                        let admitted = if offset == offset_of!(Frame, source_ordinal) as i32 {
                            self.source_stores.contains(&inst)
                        } else if offset == offset_of!(Frame, instruction_steps) as i32 {
                            self.jumps.iter().any(|receipt| receipt.step_store == inst)
                        } else if offset == offset_of!(Frame, result) as i32 {
                            self.scalars
                                .iter()
                                .any(|receipt| receipt.result_store == inst)
                        } else if offset == offset_of!(Frame, operation_phase) as i32 {
                            self.scalars
                                .iter()
                                .any(|receipt| receipt.phase_store == inst)
                                || self
                                    .outcomes
                                    .iter()
                                    .any(|receipt| receipt.phase_store == inst)
                        } else if offset == offset_of!(Frame, input_mask) as i32 {
                            self.scalars.iter().any(|receipt| {
                                receipt.prepare_input_clear == inst
                                    || receipt.publish_input_clear == inst
                            })
                        } else if offset == offset_of!(Frame, result_mask) as i32 {
                            self.scalars.iter().any(|receipt| {
                                receipt.source_clear == inst
                                    || receipt.prepare_result_clear == inst
                                    || receipt.mask_store == inst
                            }) || self.outcomes.iter().any(|receipt| {
                                receipt.prefix_clear == Some(inst)
                                    || receipt.completed_clear == Some(inst)
                            })
                        } else {
                            false
                        };
                        if !admitted {
                            return Err(TransactionPlanRejection::Semantic);
                        }
                    }
                    _ => {}
                }
            }
        }
        let actual_calls = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .filter(|inst| {
                matches!(
                    function.dfg.insts[*inst].opcode(),
                    Opcode::Call | Opcode::CallIndirect
                )
            })
            .count();
        if actual_calls != self.calls.len() {
            return Err(TransactionPlanRejection::Semantic);
        }
        let mut expected_calls = Vec::new();
        for (ordinal, site) in plan.sites().iter().enumerate() {
            if matches!(
                site.kind,
                TransactionSiteKind::Frontier(_) | TransactionSiteKind::ArithmeticCandidate
            ) || pure_successor(plan, ordinal as u32).is_some()
                || costs.conditional_catch_end(ordinal as u32)
            {
                let first = pure_successor(plan, ordinal as u32)
                    .and_then(|end| frontier_at(plan, end))
                    .unwrap_or(ordinal as u32);
                expected_calls.push(first);
                if let Some((interval, _)) = scalar_operator(plan, costs, ordinal as u32) {
                    expected_calls.push(fused_frontier(plan, interval).unwrap_or(ordinal as u32));
                }
            }
        }
        if expected_calls.len() != self.calls.len() {
            return Err(TransactionPlanRejection::Semantic);
        }
        for ((ordinal, inst), expected) in self.calls.iter().zip(expected_calls) {
            if *ordinal != expected {
                return Err(TransactionPlanRejection::Semantic);
            }
            let InstructionData::Call { func_ref, .. } = function.dfg.insts[*inst] else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if func_ref != self.thunk {
                return Err(TransactionPlanRejection::Semantic);
            }
            let signature = &function.dfg.signatures[function.dfg.ext_funcs[func_ref].signature];
            if signature.call_conv != CallConv::SystemV
                || signature.params
                    != [
                        AbiParam::new(I64),
                        AbiParam::new(I64),
                        AbiParam::new(I64),
                        AbiParam::new(I64),
                        AbiParam::new(I32),
                    ]
                || signature.returns != [AbiParam::new(I32)]
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let args = function.dfg.inst_args(*inst);
            if args.len() != 5
                || args[..4] != [parameters[3], parameters[0], parameters[1], parameters[2]]
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let ValueDef::Result(constant, _) = function.dfg.value_def(args[4]) else {
                return Err(TransactionPlanRejection::Semantic);
            };
            if !matches!(function.dfg.insts[constant], InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } if imm.bits() == i64::from(*ordinal))
            {
                return Err(TransactionPlanRejection::Semantic);
            }
        }
        Ok(())
    }
}

/// Lower canonical operation frontiers into a closed local-thunk CFG.
///
/// Sources without a sealed scalar interval still exit before their original
/// instruction. This intermediate draft is not sufficient for activation.
pub(crate) fn lower_transaction_frontiers(
    object: &mut cranelift_object::ObjectModule,
    plan: &TransactionPlan,
    costs: &TransactionSourceCosts,
    thunk: cranelift_module::FuncId,
) -> Result<TransactionFrontierDraft, TransactionPlanRejection> {
    use super::transaction_entry_adapter::TransactionFramePrefix;
    use core::mem::offset_of;
    use cranelift_codegen::ir::{
        AbiParam, InstBuilder, MemFlagsData,
        condcodes::IntCC,
        types::{I32, I64},
    };
    use cranelift_codegen::isa::CallConv;
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_module::Module;
    use dreamvm_native_code::{TransactionOperationPhase, TransactionOperationResult};
    use dreamvm_native_statepoint::TransactionSiteKind;
    type Frame = TransactionFramePrefix<'static, 'static, 'static, 'static, 'static, 'static>;

    let mut context = object.make_context();
    context.func.signature.call_conv = CallConv::SystemV;
    context
        .func
        .signature
        .params
        .extend([AbiParam::new(I64); 4]);
    context.func.signature.params.push(AbiParam::new(I32));
    context.func.signature.returns.push(AbiParam::new(I32));
    let thunk = object.declare_func_in_func(thunk, &mut context.func);
    let mut calls = Vec::new();
    calls
        .try_reserve_exact(
            plan.sites()
                .len()
                .checked_mul(2)
                .ok_or(TransactionPlanRejection::Storage)?,
        )
        .map_err(|_| TransactionPlanRejection::Storage)?;
    let mut source_stores = Vec::new();
    let mut entry_branches = Vec::new();
    let mut jumps = Vec::new();
    let mut scalars = Vec::new();
    let mut outcomes = Vec::new();
    outcomes
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    source_stores
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    entry_branches
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    scalars
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    jumps
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    let mut frontend = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut context.func, &mut frontend);
    let entry = builder.create_block();
    let invalid = builder.create_block();
    let deopt = builder.create_block();
    let mut blocks = Vec::new();
    blocks
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    for _ in plan.sites() {
        blocks.push(builder.create_block());
    }
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let runtime = builder.block_params(entry)[0];
    let code = builder.block_params(entry)[1];
    let frame = builder.block_params(entry)[2];
    let operation = builder.block_params(entry)[3];
    let selector = builder.block_params(entry)[4];
    for (ordinal, &block) in blocks.iter().enumerate() {
        let next = if ordinal + 1 == blocks.len() {
            invalid
        } else {
            builder.create_block()
        };
        let matches = builder
            .ins()
            .icmp_imm(IntCC::Equal, selector, ordinal as i64);
        entry_branches.push(builder.ins().brif(matches, block, &[], next, &[]));
        if next != invalid {
            builder.switch_to_block(next);
        }
    }
    for (ordinal, site) in plan.sites().iter().enumerate() {
        builder.switch_to_block(blocks[ordinal]);
        let ordinal_value = builder.ins().iconst(I32, ordinal as i64);
        source_stores.push(builder.ins().store(
            MemFlagsData::new(),
            ordinal_value,
            frame,
            offset_of!(Frame, source_ordinal) as i32,
        ));
        if let Some(target) = costs.jumps.get(ordinal).copied().flatten() {
            let steps = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, instruction_steps) as i32,
            );
            let limit = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, step_cap) as i32,
            );
            let preemptible = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, preemptible) as i32,
            );
            let pressure = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, allocation_pressure) as i32,
            );
            let maximum = builder.ins().iconst(I32, u32::MAX as i64);
            let is_maximum = builder.ins().icmp(IntCC::Equal, steps, maximum);
            let incremented = builder.ins().iadd_imm(steps, 1);
            let next_steps = builder.ins().select(is_maximum, maximum, incremented);
            let at_cap = builder
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, next_steps, limit);
            let under_pressure = builder.ins().icmp_imm(IntCC::NotEqual, pressure, 0);
            let either_stop = builder.ins().bor(at_cap, under_pressure);
            let can_preempt = builder.ins().icmp_imm(IntCC::NotEqual, preemptible, 0);
            let stop = builder.ins().band(either_stop, can_preempt);
            let execute = builder.create_block();
            let branch = builder.ins().brif(stop, deopt, &[], execute, &[]);
            builder.switch_to_block(execute);
            let step_store = builder.ins().store(
                MemFlagsData::new(),
                next_steps,
                frame,
                offset_of!(Frame, instruction_steps) as i32,
            );
            let jump = builder.ins().jump(blocks[target as usize], &[]);
            jumps.push(TransactionJumpReceipt {
                ordinal: ordinal as u32,
                loads: [steps, limit, preemptible, pressure],
                maximum,
                is_maximum,
                incremented,
                next_steps,
                at_cap,
                under_pressure,
                either_stop,
                can_preempt,
                stop,
                branch,
                execute,
                step_store,
                jump,
            });
            continue;
        }
        let pure_target = pure_successor(plan, ordinal as u32);
        if !matches!(
            site.kind,
            TransactionSiteKind::Frontier(_) | TransactionSiteKind::ArithmeticCandidate
        ) && pure_target.is_none()
            && !costs.conditional_catch_end(ordinal as u32)
        {
            builder.ins().jump(deopt, &[]);
            continue;
        }
        let scalar = scalar_operator(plan, costs, ordinal as u32);
        if let Some((interval, arithmetic)) = scalar {
            use SelectedSmallArithmeticOperator as Op;
            use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN};
            let clear_result = builder.ins().iconst(I32, 0);
            let source_clear = builder.ins().store(
                MemFlagsData::new(),
                clear_result,
                frame,
                offset_of!(Frame, result_mask) as i32,
            );
            let mask = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, input_mask) as i32,
            );
            let prepared_ordinal = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, prepared_ordinal) as i32,
            );
            let complete = builder.ins().icmp_imm(IntCC::Equal, mask, 3);
            let exact_source = builder
                .ins()
                .icmp(IntCC::Equal, prepared_ordinal, ordinal_value);
            let ready = builder.ins().band(complete, exact_source);
            let prepared = builder.create_block();
            let prepare = builder.create_block();
            let ready_branch = builder.ins().brif(ready, prepared, &[], prepare, &[]);
            builder.switch_to_block(prepare);
            let clear = builder.ins().iconst(I32, 0);
            let prepare_input_clear = builder.ins().store(
                MemFlagsData::new(),
                clear,
                frame,
                offset_of!(Frame, input_mask) as i32,
            );
            let prepare_result_clear = builder.ins().store(
                MemFlagsData::new(),
                clear,
                frame,
                offset_of!(Frame, result_mask) as i32,
            );
            let phase = builder
                .ins()
                .iconst(I32, TransactionOperationPhase::PrepareScalar as i64);
            let phase_store = builder.ins().store(
                MemFlagsData::new(),
                phase,
                frame,
                offset_of!(Frame, operation_phase) as i32,
            );
            let call = builder
                .ins()
                .call(thunk, &[operation, runtime, code, frame, ordinal_value]);
            calls.push((ordinal as u32, call));
            let result = builder.inst_results(call)[0];
            let escaped = builder.create_block();
            let is_prepared = builder.ins().icmp_imm(
                IntCC::Equal,
                result,
                TransactionOperationResult::Prepared as i64,
            );
            let prepared_branch = builder.ins().brif(is_prepared, prepared, &[], escaped, &[]);
            builder.switch_to_block(escaped);
            let valid_low = builder.ins().icmp_imm(
                IntCC::UnsignedGreaterThanOrEqual,
                result,
                TransactionOperationResult::BeforeSourceDeopt as i64,
            );
            let valid_high = builder.ins().icmp_imm(
                IntCC::UnsignedLessThanOrEqual,
                result,
                TransactionOperationResult::Panicked as i64,
            );
            let valid = builder.ins().band(valid_low, valid_high);
            let return_result = builder.create_block();
            let escape_branch = builder.ins().brif(valid, return_result, &[], invalid, &[]);
            builder.switch_to_block(return_result);
            let return_inst = builder.ins().return_(&[result]);
            builder.switch_to_block(prepared);
            let mask = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, input_mask) as i32,
            );
            let complete = builder.ins().icmp_imm(IntCC::Equal, mask, 3);
            let prepared_ordinal = builder.ins().load(
                I32,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, prepared_ordinal) as i32,
            );
            let exact_source = builder
                .ins()
                .icmp(IntCC::Equal, prepared_ordinal, ordinal_value);
            let valid = builder.ins().band(complete, exact_source);
            let calculate = builder.create_block();
            let prepared_check = valid;
            let check_branch = builder.ins().brif(valid, calculate, &[], invalid, &[]);
            builder.switch_to_block(calculate);
            let left = builder.ins().load(
                I64,
                MemFlagsData::new(),
                frame,
                offset_of!(Frame, inputs) as i32,
            );
            let right = builder.ins().load(
                I64,
                MemFlagsData::new(),
                frame,
                (offset_of!(Frame, inputs) + 8) as i32,
            );
            let value = match arithmetic {
                Op::Add => builder.ins().iadd(left, right),
                Op::Subtract => builder.ins().isub(left, right),
                Op::Multiply => builder.ins().imul(left, right),
                Op::BitAnd => builder.ins().band(left, right),
                Op::BitOr => builder.ins().bor(left, right),
                Op::BitXor => builder.ins().bxor(left, right),
                Op::Divide | Op::Remainder => unreachable!("scalar selection excludes division"),
            };
            let biased = builder.ins().iadd_imm(value, -FIXNUM_MIN);
            let range_fits = builder.ins().icmp_imm(
                IntCC::UnsignedLessThanOrEqual,
                biased,
                FIXNUM_MAX - FIXNUM_MIN,
            );
            let mut fits = range_fits;
            let mut multiply_fits = None;
            if arithmetic == Op::Multiply {
                let high = builder.ins().smulhi(left, right);
                let sign = builder.ins().sshr_imm(value, 63);
                let wide_fits = builder.ins().icmp(IntCC::Equal, high, sign);
                fits = builder.ins().band(fits, wide_fits);
                multiply_fits = Some((high, sign, wide_fits));
            }
            let publish = builder.create_block();
            let scalar_branch = builder.ins().brif(fits, publish, &[], deopt, &[]);
            builder.switch_to_block(publish);
            let clear = builder.ins().iconst(I32, 0);
            let publish_input_clear = builder.ins().store(
                MemFlagsData::new(),
                clear,
                frame,
                offset_of!(Frame, input_mask) as i32,
            );
            let result_store = builder.ins().store(
                MemFlagsData::new(),
                value,
                frame,
                offset_of!(Frame, result) as i32,
            );
            let mask = builder.ins().iconst(I32, 1);
            let mask_store = builder.ins().store(
                MemFlagsData::new(),
                mask,
                frame,
                offset_of!(Frame, result_mask) as i32,
            );
            scalars.push(TransactionScalarReceipt {
                ordinal: ordinal as u32,
                source_clear,
                prepare_input_clear,
                prepare_result_clear,
                publish_input_clear,
                ready,
                ready_branch,
                prepared,
                prepare,
                phase_store,
                prepare_call: call,
                prepared_branch,
                escaped,
                escape_branch,
                return_block: return_result,
                return_inst,
                prepared_check,
                check_branch,
                calculate,
                left,
                right,
                result: value,
                biased,
                range_fits,
                multiply_fits,
                fits,
                branch: scalar_branch,
                publish,
                result_store,
                mask_store,
            });
            let fused = fused_frontier(plan, interval);
            let call_ordinal = fused.unwrap_or(ordinal as u32);
            let phase = if fused.is_some() {
                TransactionOperationPhase::ExecuteFrontier
            } else {
                TransactionOperationPhase::PublishPrefix
            };
            let phase = builder.ins().iconst(I32, phase as i64);
            let phase_store = builder.ins().store(
                MemFlagsData::new(),
                phase,
                frame,
                offset_of!(Frame, operation_phase) as i32,
            );
            let call_ordinal_value = builder.ins().iconst(I32, i64::from(call_ordinal));
            let call = builder.ins().call(
                thunk,
                &[operation, runtime, code, frame, call_ordinal_value],
            );
            calls.push((call_ordinal, call));
            let (_, end) = interval.successors();
            let targets: Vec<u32> = if let Some(frontier) = fused {
                frontier_targets(plan, frontier)
            } else {
                vec![end]
            };
            outcomes.push(emit_transaction_outcome(
                &mut builder,
                ordinal as u32,
                phase_store,
                None,
                call,
                &targets,
                &blocks,
                invalid,
                true,
            )?);
            continue;
        }
        let fused_pure = pure_target.and_then(|end| frontier_at(plan, end));
        let mut prefix_clear = None;
        let operation_phase = if pure_target.is_some() {
            let clear = builder.ins().iconst(I32, 0);
            prefix_clear = Some(builder.ins().store(
                MemFlagsData::new(),
                clear,
                frame,
                offset_of!(Frame, result_mask) as i32,
            ));
            if fused_pure.is_some() {
                TransactionOperationPhase::ExecuteFrontier
            } else {
                TransactionOperationPhase::PublishPrefix
            }
        } else {
            TransactionOperationPhase::ExecuteFrontier
        };
        let phase = builder.ins().iconst(I32, operation_phase as i64);
        let phase_store = builder.ins().store(
            MemFlagsData::new(),
            phase,
            frame,
            offset_of!(Frame, operation_phase) as i32,
        );
        let call_ordinal = fused_pure.unwrap_or(ordinal as u32);
        let call_ordinal_value = builder.ins().iconst(I32, i64::from(call_ordinal));
        let call = builder.ins().call(
            thunk,
            &[operation, runtime, code, frame, call_ordinal_value],
        );
        calls.push((call_ordinal, call));
        let targets: Vec<u32> = if let Some(frontier) = fused_pure {
            frontier_targets(plan, frontier)
        } else if let Some(target) = pure_target {
            vec![target]
        } else {
            frontier_targets(plan, ordinal as u32)
        };
        outcomes.push(emit_transaction_outcome(
            &mut builder,
            ordinal as u32,
            phase_store,
            prefix_clear,
            call,
            &targets,
            &blocks,
            invalid,
            false,
        )?);
    }
    builder.switch_to_block(deopt);
    let result = builder
        .ins()
        .iconst(I32, TransactionOperationResult::BeforeSourceDeopt as i64);
    builder.ins().return_(&[result]);
    builder.switch_to_block(invalid);
    let result = builder.ins().iconst(I32, u32::MAX as i64);
    builder.ins().return_(&[result]);
    builder.seal_all_blocks();
    builder.finalize();
    let draft = TransactionFrontierDraft {
        context,
        calls,
        source_blocks: blocks,
        source_stores,
        entry_branches,
        jumps,
        scalars,
        outcomes,
        invalid,
        deopt,
        thunk,
    };
    draft.verify_calls(plan, costs)?;
    Ok(draft)
}

fn scalar_operator(
    plan: &TransactionPlan,
    costs: &TransactionSourceCosts,
    ordinal: u32,
) -> Option<(
    dreamvm_native_statepoint::TransactionScalarInterval,
    SelectedSmallArithmeticOperator,
)> {
    use SelectedSmallArithmeticOperator as Op;
    let operation = costs.arithmetic(ordinal)?;
    if matches!(operation, Op::Divide | Op::Remainder) {
        return None;
    }
    let interval = costs.scalar.get(ordinal as usize).copied().flatten()?;
    let (_, end) = interval.successors();
    plan.sites().get(end as usize)?;
    Some((interval, operation))
}

fn pure_successor(plan: &TransactionPlan, ordinal: u32) -> Option<u32> {
    let prefix = plan.pure_prefix(ordinal)?;
    let end = ordinal.checked_add(u32::try_from(prefix.len()).ok()?)?;
    plan.sites().get(end as usize)?;
    Some(end)
}

fn frontier_targets(plan: &TransactionPlan, ordinal: u32) -> Vec<u32> {
    let mut targets: Vec<_> = plan
        .successors(ordinal)
        .filter_map(|edge| edge.ordinal)
        .collect();
    if dreamvm_interp::TRANSACTION_ADVANCES_ADJACENT_PROJECTIONS
        && let Some(terminal) = plan.adjacent_tuple_projection_terminal(ordinal)
        && !targets.contains(&terminal)
    {
        targets.push(terminal);
    }
    targets
}

fn fused_frontier(
    plan: &TransactionPlan,
    interval: dreamvm_native_statepoint::TransactionScalarInterval,
) -> Option<u32> {
    let (_, end) = interval.successors();
    frontier_at(plan, end)
}

fn frontier_at(plan: &TransactionPlan, ordinal: u32) -> Option<u32> {
    matches!(
        plan.sites().get(ordinal as usize)?.kind,
        dreamvm_native_statepoint::TransactionSiteKind::Frontier(_)
    )
    .then_some(ordinal)
}

#[allow(
    clippy::too_many_arguments,
    reason = "retain exact source and emitted control receipts"
)]
fn emit_transaction_outcome(
    builder: &mut cranelift_frontend::FunctionBuilder<'_>,
    source: u32,
    phase_store: cranelift_codegen::ir::Inst,
    prefix_clear: Option<cranelift_codegen::ir::Inst>,
    call: cranelift_codegen::ir::Inst,
    targets: &[u32],
    source_blocks: &[cranelift_codegen::ir::Block],
    invalid: cranelift_codegen::ir::Block,
    clear_result: bool,
) -> Result<TransactionOutcomeReceipt, TransactionPlanRejection> {
    use super::transaction_entry_adapter::TransactionFramePrefix;
    use core::mem::offset_of;
    use cranelift_codegen::ir::{InstBuilder, MemFlagsData, condcodes::IntCC, types::I32};
    use dreamvm_native_code::TransactionOperationResult;
    type Frame = TransactionFramePrefix<'static, 'static, 'static, 'static, 'static, 'static>;
    let result = builder.inst_results(call)[0];
    let completed = builder.create_block();
    let escaped = builder.create_block();
    let is_complete = builder.ins().icmp_imm(
        IntCC::Equal,
        result,
        TransactionOperationResult::Completed as i64,
    );
    let completion_branch = builder
        .ins()
        .brif(is_complete, completed, &[], escaped, &[]);
    builder.switch_to_block(escaped);
    let valid_low = builder.ins().icmp_imm(
        IntCC::UnsignedGreaterThanOrEqual,
        result,
        TransactionOperationResult::BeforeSourceDeopt as i64,
    );
    let valid_high = builder.ins().icmp_imm(
        IntCC::UnsignedLessThanOrEqual,
        result,
        TransactionOperationResult::Panicked as i64,
    );
    let valid = builder.ins().band(valid_low, valid_high);
    let return_block = builder.create_block();
    let escape_branch = builder.ins().brif(valid, return_block, &[], invalid, &[]);
    builder.switch_to_block(return_block);
    let return_inst = builder.ins().return_(&[result]);
    builder.switch_to_block(completed);
    // The original frame is the third parameter of the source-bound body.
    let entry = builder
        .func
        .layout
        .entry_block()
        .ok_or(TransactionPlanRejection::Semantic)?;
    let frame = builder.block_params(entry)[2];
    let completed_clear = if clear_result {
        let clear = builder.ins().iconst(I32, 0);
        Some(builder.ins().store(
            MemFlagsData::new(),
            clear,
            frame,
            offset_of!(Frame, result_mask) as i32,
        ))
    } else {
        None
    };
    let successor = builder.ins().load(
        I32,
        MemFlagsData::new(),
        frame,
        offset_of!(Frame, source_ordinal) as i32,
    );
    let mut target_branches = Vec::new();
    target_branches
        .try_reserve_exact(targets.len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    for (index, target) in targets.iter().enumerate() {
        let destination = *source_blocks
            .get(*target as usize)
            .ok_or(TransactionPlanRejection::Semantic)?;
        let next = if index + 1 == targets.len() {
            invalid
        } else {
            builder.create_block()
        };
        let matches = builder
            .ins()
            .icmp_imm(IntCC::Equal, successor, i64::from(*target));
        target_branches.push(builder.ins().brif(matches, destination, &[], next, &[]));
        if next != invalid {
            builder.switch_to_block(next);
        }
    }
    let empty_jump = if targets.is_empty() {
        Some(builder.ins().jump(invalid, &[]))
    } else {
        None
    };
    Ok(TransactionOutcomeReceipt {
        source,
        phase_store,
        prefix_clear,
        completed_clear,
        call,
        completed,
        escaped,
        completion_branch,
        escape_branch,
        return_block,
        return_inst,
        successor,
        target_branches,
        empty_jump,
    })
}

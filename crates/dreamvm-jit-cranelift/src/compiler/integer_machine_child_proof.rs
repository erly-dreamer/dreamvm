//! Independent completed-CLIF qualification for the selected integer ABI 2.2.
//! Emitter labels or a declared import graph do not authorize a pointer call.
use super::*;
use crate::execution_word_lowering::{
    IntegerBodyDraft,
    entry_adapter::{
        CodePrefix, FramePrefix, MachineChildReceipt, MachineChildTarget, RuntimePrefix,
    },
};
use core::mem::offset_of;
use cranelift_codegen::ir::{Inst, InstructionData, Opcode, ValueDef};
use cranelift_codegen::{dominator_tree::DominatorTree, flowgraph::ControlFlowGraph};
use dreamvm_ir::XRegisterClobber;
use dreamvm_ir::{
    CallTarget, ControlFlowEdgeKind, InstructionReachability, InstructionSource, Register,
};
use dreamvm_native_code::{ArtifactKeyDigest, Fingerprint};
use sha2::{Digest, Sha256};

#[path = "integer_scalar_flow.rs"]
mod scalar_flow;
use std::hash::{Hash, Hasher};

pub(crate) struct VerifiedIntegerMachineChildClif {
    identity: NativeFunctionIdentity,
    stencil: Fingerprint,
}
pub(crate) struct IntegerMachineChildObjectProof {
    key: ArtifactKeyDigest,
    object: Fingerprint,
}
struct StencilDigest(Sha256);
impl Hasher for StencilDigest {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
    fn finish(&self) -> u64 {
        u64::from_le_bytes(
            self.0.clone().finalize()[..8]
                .try_into()
                .expect("SHA256 has eight bytes"),
        )
    }
}
fn stencil_digest(function: &Function) -> Fingerprint {
    // FunctionStencil::Hash includes the complete DFG, including detached
    // instructions. This process-local seal is not a persistent hash format.
    let mut hash = StencilDigest(Sha256::new());
    function.stencil.hash(&mut hash);
    for (_, name) in function.params.user_named_funcs().iter() {
        hash.write(&name.namespace.to_le_bytes());
        hash.write(&name.index.to_le_bytes());
    }
    Fingerprint::new(hash.0.finalize().into())
}
impl VerifiedIntegerMachineChildClif {
    pub(crate) fn matches(&self, identity: NativeFunctionIdentity, function: &Function) -> bool {
        self.identity == identity && self.stencil == stencil_digest(function)
    }
    /// Seal the finished bytes after the caller compiles these exact checked
    /// contexts and the closed-object inspector accepts their relocations.
    /// This boundary trusts Cranelift code generation; it does not decode
    /// machine instructions or accept an object supplied outside that path.
    pub(crate) fn seal_object(
        self,
        entry: Self,
        key: ArtifactKeyDigest,
        bytes: &[u8],
    ) -> Option<IntegerMachineChildObjectProof> {
        if self.identity.role() != NativeFunctionRole::ExecutionWordIntegerBody
            || entry.identity.role() != NativeFunctionRole::ExecutionWordIntegerEntry
            || self.identity.entry_label() != entry.identity.entry_label()
            || bytes.is_empty()
        {
            return None;
        }
        Some(IntegerMachineChildObjectProof {
            key,
            object: Fingerprint::new(Sha256::digest(bytes).into()),
        })
    }
}
impl IntegerMachineChildObjectProof {
    pub(crate) fn matches(&self, artifact: &StaticModuleArtifact) -> bool {
        self.key == artifact.manifest.key().digest()
            && self.object == Fingerprint::new(Sha256::digest(&artifact.object).into())
    }
    pub(crate) fn commitment(self) -> (ArtifactKeyDigest, Fingerprint) {
        (self.key, self.object)
    }
}
fn same(function: &Function, a: Value, b: Value) -> bool {
    function.dfg.resolve_aliases(a) == function.dfg.resolve_aliases(b)
}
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
fn loaded(function: &Function, value: Value, offset: usize) -> Option<Value> {
    if function.dfg.value_type(value) != I64 {
        return None;
    }
    let ValueDef::Result(inst, _) = function.dfg.value_def(function.dfg.resolve_aliases(value))
    else {
        return None;
    };
    match function.dfg.insts[inst] {
        InstructionData::Load {
            opcode: Opcode::Load,
            arg,
            offset: actual,
            ..
        } if i32::from(actual) == offset as i32 => Some(arg),
        _ => None,
    }
}
fn last_store(
    function: &Function,
    call: Inst,
    base: Value,
    offset: usize,
) -> Option<(Inst, Value)> {
    let block = function.layout.inst_block(call)?;
    function
        .layout
        .block_insts(block)
        .take_while(|inst| *inst != call)
        .filter_map(|inst| match function.dfg.insts[inst] {
            InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset: actual,
                ..
            } if function.dfg.value_type(args[0]) == I64
                && same(function, args[1], base)
                && i32::from(actual) == offset as i32 =>
            {
                Some((inst, args[0]))
            }
            _ => None,
        })
        .last()
}
fn has_guard(
    function: &Function,
    cfg: &ControlFlowGraph,
    dom: &DominatorTree,
    call: Inst,
    fallback: Block,
    condition: IntCC,
    left: Value,
    right: Option<Value>,
    immediate: Option<u64>,
) -> bool {
    function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .any(|branch| {
            let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
                return false;
            };
            if blocks[1].block(&function.dfg.value_lists) != fallback {
                return false;
            }
            let ValueDef::Result(compare, _) =
                function.dfg.value_def(function.dfg.resolve_aliases(arg))
            else {
                return false;
            };
            let InstructionData::IntCompare {
                opcode: Opcode::Icmp,
                args,
                cond,
            } = function.dfg.insts[compare]
            else {
                return false;
            };
            cond == condition
                && same(function, args[0], left)
                && (right.is_some_and(|value| same(function, args[1], value))
                    || immediate.is_some_and(|value| constant(function, args[1]) == Some(value)))
                && dom.dominates(branch, call, &function.layout)
                && dom.dominates(
                    blocks[0].block(&function.dfg.value_lists),
                    call,
                    &function.layout,
                )
                && !cycle_bypasses(
                    function,
                    cfg,
                    call,
                    function
                        .layout
                        .inst_block(branch)
                        .expect("layout branch belongs to a block"),
                )
        })
}
fn cycle_bypasses(function: &Function, cfg: &ControlFlowGraph, call: Inst, guard: Block) -> bool {
    let Some(start) = function.layout.inst_block(call) else {
        return true;
    };
    let mut pending: Vec<_> = cfg.succ_iter(start).collect();
    let mut visited = BTreeSet::new();
    while let Some(block) = pending.pop() {
        if block == guard {
            continue;
        }
        if block == start {
            return true;
        }
        if visited.insert(block) {
            pending.extend(cfg.succ_iter(block));
        }
    }
    false
}
fn inventory(function: &Function) -> impl Iterator<Item = (Inst, Opcode)> + '_ {
    (0..function.dfg.num_insts())
        .map(|index| {
            let inst = Inst::from_u32(u32::try_from(index).expect("DFG entity fits its index"));
            (inst, function.dfg.insts[inst].opcode())
        })
        .filter(|(_, opcode)| opcode.is_call())
}

fn verify_effect_inventory(function: &Function) -> Option<()> {
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        let opcode = function.dfg.insts[inst].opcode();
        let effect = opcode.is_call()
            || opcode.is_branch()
            || opcode.is_return()
            || opcode.is_terminator()
            || opcode.can_load()
            || opcode.can_store()
            || opcode.can_trap()
            || opcode.other_side_effects();
        // All admitted effects must belong to the emitted layout. Calls,
        // memory operations and protocol boundaries have exact proofs below;
        // ordinary Jump/Brif instructions use that attached CFG. Pure SSA
        // operations cannot introduce another effect. Inspect the full DFG
        // so detached effects cannot escape this inventory.
        if effect && function.layout.inst_block(inst).is_none() {
            return None;
        }
        if effect
            && !matches!(
                opcode,
                Opcode::Call
                    | Opcode::CallIndirect
                    | Opcode::Jump
                    | Opcode::Brif
                    | Opcode::Return
                    | Opcode::Load
                    | Opcode::Store
                    | Opcode::AtomicLoad
            )
        {
            return None;
        }
    }
    Some(())
}

/// The only additional memory domain admitted by this one-child body. Values
/// are recovered from the actual call operands, not emitter-supplied labels.
struct ChildMemory {
    target: Value,
    code: Value,
    frame: Value,
    receipt: Value,
    x: Value,
    metadata: Value,
    writes: BTreeSet<Inst>,
    guarded: Vec<Value>,
    fallback: Block,
    call: Inst,
    debit: Inst,
    admission: BTreeSet<Block>,
    status_store: Inst,
    settlement: BTreeSet<Block>,
    returned_reductions: Inst,
    callee_interrupt_load: Inst,
}

struct ScalarBinaryMemory {
    calls: BTreeSet<Inst>,
    reads: BTreeSet<Inst>,
}

fn word_offset(offset: i32, words: usize) -> bool {
    offset >= 0 && offset % 8 == 0 && (offset as usize) / 8 < words
}

fn definition(function: &Function, value: Value) -> Option<Inst> {
    match function.dfg.value_def(function.dfg.resolve_aliases(value)) {
        ValueDef::Result(inst, _) => Some(inst),
        _ => None,
    }
}

fn comparison(
    function: &Function,
    value: Value,
    condition: IntCC,
    left: Value,
    right: Value,
) -> bool {
    definition(function, value).is_some_and(|inst| {
        matches!(function.dfg.insts[inst],
        InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args }
            if cond == condition && same(function, args[0], left) && same(function, args[1], right))
    })
}

/// Taking the true edge must be the only way to enter its accepted block.
/// Dominating the block alone would also admit a rejected edge routed there.
fn parent_guard(
    function: &Function,
    cfg: &ControlFlowGraph,
    dom: &DominatorTree,
    branch: Inst,
    access: Inst,
) -> bool {
    let InstructionData::Brif { blocks, .. } = function.dfg.insts[branch] else {
        return false;
    };
    let accepted = blocks[0].block(&function.dfg.value_lists);
    accepted != blocks[1].block(&function.dfg.value_lists)
        && cfg.pred_iter(accepted).all(|pred| pred.inst == branch)
        && dom.dominates(branch, access, &function.layout)
        && dom.dominates(accepted, access, &function.layout)
        && !cycle_bypasses(
            function,
            cfg,
            access,
            function.layout.inst_block(branch).expect("attached branch"),
        )
}

/// Both parent operations use exactly parents + index * 16. Pushes retain
/// their unsigned bound; scalar flow proves pops from the bounded current
/// count and its positive-count edge. No general alias/range engine is used.
fn parent_address(
    function: &Function,
    cfg: &ControlFlowGraph,
    dom: &DominatorTree,
    access: Inst,
    address: Value,
    params: &[Value],
    bounded_pop: bool,
) -> bool {
    let Some(entry) = function.layout.blocks().next() else {
        return false;
    };
    let Some(bounds) = function.layout.last_inst(entry) else {
        return false;
    };
    let InstructionData::Brif { blocks, .. } = function.dfg.insts[bounds] else {
        return false;
    };
    // An unreachable induction cycle cannot establish its own entry bound.
    if !dom.dominates(bounds, access, &function.layout)
        || !dom.dominates(
            blocks[0].block(&function.dfg.value_lists),
            access,
            &function.layout,
        )
    {
        return false;
    }
    let Some(add) = definition(function, address) else {
        return false;
    };
    let InstructionData::Binary {
        opcode: Opcode::Iadd,
        args,
    } = function.dfg.insts[add]
    else {
        return false;
    };
    if !same(function, args[0], params[2]) {
        return false;
    }
    let Some(scale) = definition(function, args[1]) else {
        return false;
    };
    let InstructionData::Binary {
        opcode: Opcode::Imul,
        args,
    } = function.dfg.insts[scale]
    else {
        return false;
    };
    if constant(function, args[1]) != Some(16) {
        return false;
    }
    let index = args[0];
    if bounded_pop {
        return true;
    }
    function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .any(|branch| {
            let InstructionData::Brif { arg, .. } = function.dfg.insts[branch] else {
                return false;
            };
            comparison(function, arg, IntCC::UnsignedLessThan, index, params[3])
                && parent_guard(function, cfg, dom, branch, access)
        })
}

/// Admit canonical stores only through the original finite publication facts.
/// Dead-role normalization is complete and unique, not an arbitrary write
/// permission for the physical canonical banks.
fn publication_writes(draft: &IntegerBodyDraft, params: &[Value]) -> Option<BTreeSet<Inst>> {
    let function = &draft.context.func;
    let mut writes = BTreeSet::new();
    let used_x: [bool; dreamvm_native_statepoint::INTEGER_RUNNING_X_WORDS] =
        std::array::from_fn(|index| {
            draft
                .execution
                .iter()
                .flat_map(|ir| ir.instructions())
                .any(|node| {
                    draft
                        .initialization
                        .iter()
                        .find_map(|proof| proof.at(node.source))
                        .is_some_and(|initialized| initialized.contains(Register::X(index as u16)))
                })
        });
    let proof = dreamvm_term::execution_word_proof();
    for exit in &draft.exits {
        for inst in exit
            .term_stores
            .iter()
            .map(|(_, inst, _)| *inst)
            .chain(exit.scalar_stores.iter().map(|(_, inst)| *inst))
        {
            if !writes.insert(inst) {
                return None;
            }
        }
        let initialized = draft
            .initialization
            .iter()
            .find_map(|proof| proof.at(exit.source))?;
        let node = draft.semantic_site(exit.source)?;
        let InstructionReachability::Reachable(state) = node.reachability else {
            return None;
        };
        let frame_words = match state.frame {
            dreamvm_ir::FrameState::NoFrame => 0,
            dreamvm_ir::FrameState::Open { slots } => slots,
        };
        let expected: Vec<_> = used_x
            .iter()
            .enumerate()
            .filter_map(|(index, used)| {
                let register = Register::X(index as u16);
                (*used && !initialized.contains(register)).then_some(register)
            })
            .chain((0..frame_words).filter_map(|index| {
                let register = Register::Y(index);
                (!initialized.contains(register)).then_some(register)
            }))
            .collect();
        if !exit
            .normalization_stores
            .iter()
            .map(|(register, _)| *register)
            .eq(expected)
        {
            return None;
        }
        for (register, inst) in &exit.normalization_stores {
            let InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } = function.dfg.insts[*inst]
            else {
                return None;
            };
            let (base, index, value) = match register {
                Register::X(index) => (params[0], *index, dreamvm_term::fixnum::NIL_WORD),
                Register::Y(index) => (params[1], *index, proof.execution_bits(proof.non_value())),
            };
            if function.layout.inst_block(*inst) != Some(exit.block)
                || !same(function, args[1], base)
                || i32::from(offset) != i32::from(index) * 8
                || constant(function, args[0]) != Some(value)
                || !writes.insert(*inst)
            {
                return None;
            }
        }
    }
    // Input refusal preserves the original receipt. Defensive refusal carries
    // current scalars, independently joined to every edge by scalar flow; its
    // marker is never a resumable source or an unchanged-input refusal.
    for (refusal, defensive) in [(&draft.refusal, false), (&draft.defensive_refusal, true)] {
        for ((recorded, inst), offset) in refusal.scalar_stores.into_iter().zip([0, 8, 16, 24]) {
            let InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset: actual,
                ..
            } = function.dfg.insts[inst]
            else {
                return None;
            };
            if recorded != offset
                || i32::from(actual) != offset
                || function.layout.inst_block(inst) != Some(refusal.block)
                || !same(function, args[1], params[4])
                || !writes.insert(inst)
            {
                return None;
            }
            let expected = match offset {
                0 if defensive => draft.scalar_entries.get(&refusal.block)?[0],
                24 if defensive => draft.scalar_entries.get(&refusal.block)?[1],
                0 => params[5],
                8 => params[6],
                16 => params[8],
                _ => params[9],
            };
            if defensive && offset == 16 {
                if constant(function, args[0]) != Some(u64::MAX) {
                    return None;
                }
            } else if !same(function, args[0], expected) {
                return None;
            }
        }
    }
    for parent in &draft.parents {
        if !writes.insert(parent.term_store) || !writes.insert(parent.coordinate_store) {
            return None;
        }
    }
    Some(writes)
}

/// Qualify the reader-owned forwarding record through the actual completed
/// loads, guard edges and SSA transfer. The receipt supplies instruction
/// locators; it cannot authorize an address, debit or result on its own.
fn forwarding_reads(draft: &IntegerBodyDraft, params: &[Value]) -> Option<BTreeSet<Inst>> {
    use crate::execution_word_lowering::entry_adapter::ArgumentForwardingTarget as Target;
    use dreamvm_native_statepoint::StatepointLocation;

    let function = &draft.context.func;
    let cfg = ControlFlowGraph::with_function(function);
    let dom = DominatorTree::with_function(function, &cfg);
    let mut reads = BTreeSet::new();
    let mut sources = BTreeSet::new();
    for forwarding in &draft.forwardings {
        if !sources.insert(forwarding.source.offset.index()) {
            return None;
        }
        let action = draft
            .semantic_site(forwarding.source)?
            .actions()
            .iter()
            .find(|action| {
                matches!(&action.kind, ControlFlowEdgeKind::CallReturn {
                    target: CallTarget::External { target },
                } if target.arity == 2)
            })?;
        let definitions = action.transfer.term_definitions();
        if action.transfer.x_clobber != XRegisterClobber::From(0)
            || definitions.len() != 1
            || definitions[0] != Register::X(0)
        {
            return None;
        }
        let successor = action.target?.source();
        let source_block = *draft.source_blocks.get(&forwarding.source.offset.index())?;
        if successor != forwarding.successor
            || successor.function != forwarding.source.function
            || successor.offset.index() != forwarding.source.offset.index().checked_add(1)?
            || draft.source_blocks.get(&successor.offset.index())
                != Some(&forwarding.successor_block)
            || function.layout.inst_block(forwarding.target_load) != Some(source_block)
        {
            return None;
        }
        let fallback = draft.exits.iter().find(|exit| {
            exit.source == forwarding.source
                && exit.block == forwarding.fallback
                && exit.exit as u32 == 3
        })?;
        let guards = [
            forwarding.target_guard,
            forwarding.active_guard,
            forwarding.observer_guard,
            forwarding.guard_branch,
        ];
        if cfg
            .pred_iter(fallback.block)
            .map(|pred| pred.inst)
            .collect::<BTreeSet<_>>()
            != guards.into_iter().collect()
        {
            return None;
        }
        let branch_condition = |branch| {
            let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
                return None;
            };
            (blocks[1].block(&function.dfg.value_lists) == fallback.block).then_some(arg)
        };
        let target = *function.dfg.inst_results(forwarding.target_load).first()?;
        if !same(function, target, forwarding.target)
            || !same(
                function,
                loaded(function, target, offset_of!(CodePrefix, forwarding_target))?,
                params[11],
            )
            || !compared_constant(
                function,
                branch_condition(forwarding.target_guard)?,
                IntCC::NotEqual,
                target,
                0,
            )
            || !reads.insert(forwarding.target_load)
        {
            return None;
        }
        let offsets = [
            offset_of!(Target<'static>, valid),
            offset_of!(Target<'static>, source),
            offset_of!(Target<'static>, successor),
            offset_of!(Target<'static>, arguments),
            offset_of!(Target<'static>, arguments) + 8,
            offset_of!(Target<'static>, ordinal),
            offset_of!(Target<'static>, debit),
            offset_of!(Target<'static>, callable_epoch),
            offset_of!(Target<'static>, trace_generation),
            offset_of!(Target<'static>, expected_trace_generation),
            offset_of!(Target<'static>, debugger_attached),
        ];
        if forwarding.field_loads.len() != offsets.len() {
            return None;
        }
        let mut fields = Vec::new();
        for ((recorded, inst), offset) in forwarding.field_loads.iter().zip(offsets) {
            let value = *function.dfg.inst_results(*inst).first()?;
            if *recorded != offset
                || !same(function, loaded(function, value, offset)?, target)
                || definition(function, value) != Some(*inst)
                || !parent_guard(function, &cfg, &dom, forwarding.target_guard, *inst)
                || (offset != offsets[0]
                    && !parent_guard(function, &cfg, &dom, forwarding.active_guard, *inst))
                || !reads.insert(*inst)
            {
                return None;
            }
            fields.push(value);
        }
        if !compared_constant(
            function,
            branch_condition(forwarding.active_guard)?,
            IntCC::Equal,
            fields[0],
            1,
        ) || !compared_constant(
            function,
            branch_condition(forwarding.observer_guard)?,
            IntCC::NotEqual,
            fields[8],
            0,
        ) || !compared_constant(
            function,
            branch_condition(forwarding.observer_guard)?,
            IntCC::NotEqual,
            fields[10],
            0,
        ) || !same(function, fields[6], forwarding.debit_value)
        {
            return None;
        }
        let mut atomics = Vec::new();
        for (inst, address, ty) in [
            (forwarding.trace_load, fields[8], I64),
            (
                forwarding.debugger_load,
                fields[10],
                cranelift_codegen::ir::types::I8,
            ),
            (forwarding.epoch_load, params[7], I64),
        ] {
            let InstructionData::LoadNoOffset {
                opcode: Opcode::AtomicLoad,
                arg,
                ..
            } = function.dfg.insts[inst]
            else {
                return None;
            };
            let value = *function.dfg.inst_results(inst).first()?;
            if !same(function, arg, address)
                || function.dfg.value_type(value) != ty
                || !parent_guard(function, &cfg, &dom, forwarding.observer_guard, inst)
                || !reads.insert(inst)
            {
                return None;
            }
            atomics.push(value);
        }
        let InstructionData::Binary {
            opcode: Opcode::Isub,
            args: debit_args,
        } = function.dfg.insts[forwarding.debit]
        else {
            return None;
        };
        let remaining = debit_args[0];
        let conditions = [
            compared_constant(
                function,
                forwarding.guard,
                IntCC::Equal,
                fields[1],
                forwarding.source.offset.index().checked_add(1)? as u64,
            ),
            compared_constant(
                function,
                forwarding.guard,
                IntCC::Equal,
                fields[2],
                successor.offset.index().checked_add(1)? as u64,
            ),
            conjunction_contains(function, forwarding.guard, &|value| {
                comparison(
                    function,
                    value,
                    IntCC::Equal,
                    fields[3],
                    forwarding.arguments[0],
                )
            }),
            conjunction_contains(function, forwarding.guard, &|value| {
                comparison(
                    function,
                    value,
                    IntCC::Equal,
                    fields[4],
                    forwarding.arguments[1],
                )
            }),
            compared_constant(
                function,
                forwarding.guard,
                IntCC::UnsignedLessThan,
                fields[5],
                2,
            ),
            compared_constant(
                function,
                forwarding.guard,
                IntCC::UnsignedGreaterThan,
                fields[6],
                0,
            ),
            compared_constant(
                function,
                forwarding.guard,
                IntCC::UnsignedLessThanOrEqual,
                fields[6],
                i32::MAX as u64,
            ),
            conjunction_contains(function, forwarding.guard, &|value| {
                comparison(function, value, IntCC::Equal, fields[7], params[6])
            }),
            conjunction_contains(function, forwarding.guard, &|value| {
                comparison(function, value, IntCC::Equal, atomics[2], fields[7])
            }),
            conjunction_contains(function, forwarding.guard, &|value| {
                comparison(function, value, IntCC::Equal, atomics[0], fields[9])
            }),
            compared_constant(function, forwarding.guard, IntCC::Equal, atomics[1], 0),
            conjunction_contains(function, forwarding.guard, &|value| {
                comparison(
                    function,
                    value,
                    IntCC::SignedGreaterThan,
                    remaining,
                    fields[6],
                )
            }),
        ];
        if conditions.contains(&false)
            || forwarding.checks.len() != conditions.len()
            || forwarding.checks.iter().any(|check| {
                !conjunction_contains(function, forwarding.guard, &|value| {
                    same(function, value, *check)
                })
            })
            || !same(
                function,
                branch_condition(forwarding.guard_branch)?,
                forwarding.guard,
            )
            || !same(function, debit_args[1], fields[6])
            || function.layout.inst_block(forwarding.debit) != Some(forwarding.accepted)
            || !parent_guard(
                function,
                &cfg,
                &dom,
                forwarding.guard_branch,
                forwarding.debit,
            )
        {
            return None;
        }
        let InstructionData::Brif { blocks, .. } = function.dfg.insts[forwarding.guard_branch]
        else {
            return None;
        };
        if blocks[0].block(&function.dfg.value_lists) != forwarding.accepted {
            return None;
        }
        // Every rejected edge publishes the current original operands. Join
        // actual fallback phis to those comparisons rather than accepting
        // cached token words or receipt-only argument labels.
        for (index, argument) in forwarding.arguments.iter().enumerate() {
            let (_, _, word) = fallback.term_stores.iter().find(|(location, _, _)| {
                matches!(location.location, StatepointLocation::RunningXBank { index: actual }
                    if usize::from(actual) == index)
            })?;
            for branch in guards {
                let InstructionData::Brif { blocks, .. } = &function.dfg.insts[branch] else {
                    return None;
                };
                if !same(
                    function,
                    scalar_flow::edge_value(function, *word, fallback.block, &blocks[1])?,
                    *argument,
                ) {
                    return None;
                }
            }
        }
        let selected = definition(function, forwarding.selected)?;
        let selected_args = function.dfg.inst_args(selected);
        if function.dfg.insts[selected].opcode() != Opcode::Select
            || selected_args.len() != 3
            || !compared_constant(function, selected_args[0], IntCC::Equal, fields[5], 0)
            || !same(function, selected_args[1], forwarding.arguments[0])
            || !same(function, selected_args[2], forwarding.arguments[1])
            || !same(function, forwarding.selected, forwarding.result)
            || !dom.dominates(forwarding.debit, selected, &function.layout)
        {
            return None;
        }
        let terminal = function.layout.last_inst(forwarding.accepted)?;
        let InstructionData::Jump { destination, .. } = &function.dfg.insts[terminal] else {
            return None;
        };
        if destination.block(&function.dfg.value_lists) != forwarding.successor_block {
            return None;
        }
        for (index, value) in forwarding.successor_x.iter().enumerate() {
            let actual =
                scalar_flow::edge_value(function, *value, forwarding.successor_block, destination)?;
            if if index == 0 {
                !same(function, actual, forwarding.selected)
            } else {
                constant(function, actual) != Some(dreamvm_term::fixnum::NIL_WORD)
            } {
                return None;
            }
        }
        // Forwarding introduces no memory writes, callback or additional
        // transfer after acceptance, only this debit and SSA result choice.
        if function
            .layout
            .block_insts(forwarding.accepted)
            .any(|inst| {
                let opcode = function.dfg.insts[inst].opcode();
                opcode.can_load()
                    || opcode.can_store()
                    || opcode.is_call()
                    || (opcode.is_branch() && inst != terminal)
            })
        {
            return None;
        }
    }
    Some(reads)
}

/// Close every memory instruction, including detached/unreachable ones. There
/// are no address aliases to normalize beyond SSA aliases and the one bounded
/// parent-record expression above. Unknown bases, widths and opcodes refuse.
fn verify_body_memory(
    draft: &IntegerBodyDraft,
    params: &[Value],
    child: Option<&ChildMemory>,
    bounded_pops: &BTreeSet<Inst>,
    forwarding: &BTreeSet<Inst>,
    scalar_binary: Option<&ScalarBinaryMemory>,
) -> Option<()> {
    let function = &draft.context.func;
    let cfg = ControlFlowGraph::with_function(function);
    let dom = DominatorTree::with_function(function, &cfg);
    let mut writes = publication_writes(draft, params)?;
    if let Some(child) = child {
        for inst in &child.writes {
            if !writes.insert(*inst) {
                return None;
            }
        }
    }
    let parent_accesses: BTreeSet<_> = draft
        .parents
        .iter()
        .flat_map(|parent| [parent.term_store, parent.coordinate_store])
        .chain(
            draft
                .parent_restores
                .iter()
                .flat_map(|parent| [parent.term_load, parent.coordinate_load]),
        )
        .collect();
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        let opcode = function.dfg.insts[inst].opcode();
        if !opcode.can_load() && !opcode.can_store() {
            continue;
        }
        if function.dfg.insts[inst].memflags_data(&function.dfg)
            != Some(cranelift_codegen::ir::MemFlagsData::new())
        {
            return None;
        }
        function.layout.inst_block(inst)?;
        if forwarding.contains(&inst) {
            continue;
        }
        if scalar_binary.is_some_and(|binary| binary.reads.contains(&inst)) {
            continue;
        }
        let (base, offset, write) = match function.dfg.insts[inst] {
            InstructionData::Load {
                opcode: Opcode::Load,
                arg,
                offset,
                ..
            } if function
                .dfg
                .inst_results(inst)
                .first()
                .is_some_and(|value| function.dfg.value_type(*value) == I64) =>
            {
                (arg, i32::from(offset), false)
            }
            InstructionData::Store {
                opcode: Opcode::Store,
                args,
                offset,
                ..
            } if function.dfg.value_type(args[0]) == I64 => (args[1], i32::from(offset), true),
            InstructionData::LoadNoOffset {
                opcode: Opcode::AtomicLoad,
                arg,
                ..
            } if (same(function, arg, params[7])
                || child.is_some_and(|child| inst == child.callee_interrupt_load))
                && function
                    .dfg
                    .inst_results(inst)
                    .first()
                    .is_some_and(|value| function.dfg.value_type(*value) == I64) =>
            {
                continue;
            }
            _ => return None,
        };
        if write && !writes.contains(&inst) {
            return None;
        }
        if let Some(child) = child
            && write
            && child.admission.contains(&function.layout.inst_block(inst)?)
            && inst != child.status_store
            && (function.layout.inst_block(inst) != function.layout.inst_block(child.call)
                || !dom.dominates(child.debit, inst, &function.layout)
                || dom.dominates(child.call, inst, &function.layout))
        {
            return None;
        }
        if let Some(child) = child
            && write
            && child
                .settlement
                .contains(&function.layout.inst_block(inst)?)
            && !child.writes.contains(&inst)
        {
            return None;
        }
        if parent_accesses.contains(&inst) {
            if ![0, 8].contains(&offset)
                || !parent_address(
                    function,
                    &cfg,
                    &dom,
                    inst,
                    base,
                    params,
                    bounded_pops.contains(&inst),
                )
            {
                return None;
            }
            continue;
        }
        if let Some(child) = child {
            if write && child.writes.contains(&inst) {
                continue;
            }
            if child
                .guarded
                .iter()
                .any(|value| same(function, base, *value))
            {
                if write
                    || !has_guard(
                        function,
                        &cfg,
                        &dom,
                        inst,
                        child.fallback,
                        IntCC::NotEqual,
                        base,
                        None,
                        Some(0),
                    )
                {
                    return None;
                }
                let allowed = if same(function, base, child.target) {
                    [
                        offset_of!(MachineChildTarget<'static>, body),
                        offset_of!(MachineChildTarget<'static>, code),
                        offset_of!(MachineChildTarget<'static>, view),
                        offset_of!(MachineChildTarget<'static>, epoch),
                        offset_of!(MachineChildTarget<'static>, callee_epoch),
                        offset_of!(MachineChildTarget<'static>, callee_interrupt),
                        offset_of!(MachineChildTarget<'static>, source),
                        offset_of!(MachineChildTarget<'static>, successor),
                        offset_of!(MachineChildTarget<'static>, debit),
                        offset_of!(MachineChildTarget<'static>, kind),
                    ]
                    .contains(&(offset as usize))
                } else if same(function, base, child.frame) {
                    [
                        offset_of!(FramePrefix, x),
                        offset_of!(FramePrefix, y),
                        offset_of!(FramePrefix, parents),
                        offset_of!(FramePrefix, metadata),
                        offset_of!(FramePrefix, parent_capacity),
                    ]
                    .contains(&(offset as usize))
                } else if same(function, base, child.code) {
                    offset == offset_of!(CodePrefix, target) as i32
                } else if same(function, base, child.receipt) {
                    offset == offset_of!(MachineChildReceipt, entered) as i32
                } else if same(function, base, child.x) || same(function, base, child.metadata) {
                    offset == 0
                        && defined_after_call(
                            function,
                            &dom,
                            child.call,
                            function.dfg.inst_results(inst)[0],
                        )
                } else {
                    false
                };
                if !allowed {
                    return None;
                }
                continue;
            }
            if !write
                && ((same(function, base, params[11])
                    && offset == offset_of!(CodePrefix, target) as i32)
                    || (same(function, base, params[12])
                        && [
                            offset_of!(FramePrefix, child),
                            offset_of!(FramePrefix, receipt),
                        ]
                        .contains(&(offset as usize))))
            {
                continue;
            }
        }
        if (same(function, base, params[0])
            && word_offset(offset, dreamvm_native_statepoint::INTEGER_RUNNING_X_WORDS))
            || (same(function, base, params[1])
                && word_offset(offset, dreamvm_native_statepoint::INTEGER_CURRENT_Y_WORDS))
            || (same(function, base, params[4]) && word_offset(offset, 4))
        {
            continue;
        }
        return None;
    }
    Some(())
}

/// Ordinary Refused belongs only to the closed entry prefix. Match that
/// actual prefix, including every incoming edge, so uncharged body code cannot
/// relay a numeric mismatch into its final selector-dispatch fallthrough.
fn verify_refusal_frontier(
    draft: &IntegerBodyDraft,
    params: &[Value],
    cfg: &ControlFlowGraph,
) -> Option<Block> {
    let function = &draft.context.func;
    let entry = function.layout.blocks().next()?;
    let refused = draft.refusal.block;
    let predecessors = |block, expected: &[Inst]| {
        cfg.pred_iter(block)
            .map(|pred| pred.inst)
            .collect::<BTreeSet<_>>()
            == expected.iter().copied().collect()
    };
    let equal_branch = |block, left, expected| {
        let branch = function.layout.last_inst(block)?;
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
            return None;
        };
        let InstructionData::IntCompare {
            opcode: Opcode::Icmp,
            cond: IntCC::Equal,
            args,
        } = function.dfg.insts[definition(function, arg)?]
        else {
            return None;
        };
        if !same(function, args[0], left) || constant(function, args[1]) != Some(expected) {
            return None;
        }
        Some((
            branch,
            [
                blocks[0].block(&function.dfg.value_lists),
                blocks[1].block(&function.dfg.value_lists),
            ],
        ))
    };
    let bounds = function.layout.last_inst(entry)?;
    let InstructionData::Brif { blocks, .. } = function.dfg.insts[bounds] else {
        return None;
    };
    let dispatch = blocks[0].block(&function.dfg.value_lists);
    if !predecessors(entry, &[])
        || blocks[1].block(&function.dfg.value_lists) != refused
        || !predecessors(dispatch, &[bounds])
    {
        return None;
    }
    let (selection, [fresh, mut resume]) = equal_branch(dispatch, params[8], 0)?;
    let (fresh_guard, [fresh_load, fresh_refused]) = equal_branch(fresh, params[9], 0)?;
    if fresh_refused != refused
        || !predecessors(fresh, &[selection])
        || !predecessors(fresh_load, &[fresh_guard])
    {
        return None;
    }
    let mut prefix = BTreeSet::new();
    for block in [entry, refused, dispatch, fresh] {
        if !prefix.insert(block) {
            return None;
        }
    }
    let mut incoming = selection;
    let mut sites: Vec<_> = draft.publications.iter().collect();
    sites.sort_unstable_by_key(|site| site.source.offset.index());
    for site in sites {
        if !prefix.insert(resume) || !predecessors(resume, &[incoming]) {
            return None;
        }
        let selector = site.source.offset.index().checked_add(1)? as u64;
        let (branch, [reload, next]) = equal_branch(resume, params[8], selector)?;
        if reload != site.reload_block {
            return None;
        }
        incoming = branch;
        resume = next;
    }
    if !prefix.insert(resume) || !predecessors(resume, &[incoming]) {
        return None;
    }
    let final_jump = function.layout.last_inst(resume)?;
    let InstructionData::Jump { destination, .. } = function.dfg.insts[final_jump] else {
        return None;
    };
    if destination.block(&function.dfg.value_lists) != refused
        || !predecessors(refused, &[bounds, fresh_guard, final_jump])
        || prefix.contains(&fresh_load)
        || draft
            .publications
            .iter()
            .any(|site| prefix.contains(&site.reload_block))
    {
        return None;
    }
    Some(fresh_load)
}

/// The scalar body's only canonical-to-payload boundary. A failed unpack
/// retains the input bank at its real before-instruction source, rather than
/// publishing partially unpacked SSA values or an ordinary Refused receipt.
fn verify_canonical_inputs(
    draft: &IntegerBodyDraft,
    identity: NativeFunctionIdentity,
    params: &[Value],
    cfg: &ControlFlowGraph,
    fresh: Block,
) -> Option<()> {
    use dreamvm_native_statepoint::StatepointLocation;
    let function = &draft.context.func;
    let entry_source = draft
        .execution
        .iter()
        .find(|ir| ir.source.entry.0 == identity.entry_label())?
        .instructions()
        .first()?
        .source;
    let mut starts = BTreeSet::new();
    if function.dfg.insts[function.layout.last_inst(fresh)?].opcode() == Opcode::Brif {
        starts.insert(fresh);
    }
    for site in &draft.publications {
        if function.dfg.insts[function.layout.last_inst(site.reload_block)?].opcode()
            == Opcode::Brif
        {
            starts.insert(site.reload_block);
        }
    }
    if starts.len() != draft.canonical_inputs.len() {
        return None;
    }
    let address = |location| match location {
        StatepointLocation::RunningXBank { index } => Some((params[0], i32::from(index) * 8)),
        StatepointLocation::ActivationWordSpill { word, .. } => {
            Some((params[1], i32::try_from(word).ok()? * 8))
        }
        _ => None,
    };
    let mut exits = BTreeSet::new();
    for input in &draft.canonical_inputs {
        if !starts.remove(&input.input_block)
            || !exits.insert(input.deopt)
            || input.loads.is_empty()
        {
            return None;
        }
        let publication = draft
            .publications
            .iter()
            .find(|site| site.source == input.source)?;
        if input.input_block == fresh {
            if input.source != entry_source
                || publication.reduction
                    != dreamvm_native_statepoint::StatepointReductionRule::NoAdditionalCharge
            {
                return None;
            }
        } else if input.input_block != publication.reload_block
            || cfg.pred_iter(input.input_block).count() != 1
        {
            return None;
        }
        if input.loads.len() != publication.values.len() {
            return None;
        }
        let mut block = input.input_block;
        let mut guards = BTreeSet::new();
        let mut chain = BTreeSet::new();
        for (load, expected) in input.loads.iter().zip(&publication.values) {
            if !chain.insert(block) || function.layout.inst_block(*load) != Some(block) {
                return None;
            }
            // These blocks may only load/unpack and branch. No debit, bank
            // publication, parent update or child entry can precede failure.
            if !canonical_input_block(function, block) {
                return None;
            }
            let (base, offset) = address(expected.location)?;
            let word = *function.dfg.inst_results(*load).first()?;
            if !same(function, loaded(function, word, offset as usize)?, base) {
                return None;
            }
            let guard = function.layout.last_inst(block)?;
            let [accepted, rejected] = small_word_branch(function, guard, word)?;
            if rejected != input.deopt
                || cfg
                    .pred_iter(accepted)
                    .map(|pred| pred.inst)
                    .collect::<BTreeSet<_>>()
                    != BTreeSet::from([guard])
            {
                return None;
            }
            guards.insert(guard);
            block = accepted;
        }
        if chain.contains(&block) || !canonical_input_block(function, block) {
            return None;
        }
        let InstructionData::Jump { destination, .. } =
            function.dfg.insts[function.layout.last_inst(block)?]
        else {
            return None;
        };
        if destination.block(&function.dfg.value_lists) != publication.resume_target
            || cfg
                .pred_iter(input.deopt)
                .map(|pred| pred.inst)
                .collect::<BTreeSet<_>>()
                != guards
        {
            return None;
        }
        let exit = draft.exits.iter().find(|exit| exit.block == input.deopt)?;
        if exit.source != input.source || exit.exit as u32 != 3 {
            return None;
        }
        for (location, store, word) in &exit.term_stores {
            let (base, offset) = address(location.location)?;
            let load = definition(function, *word)?;
            let dom = DominatorTree::with_function(function, cfg);
            if !same(function, loaded(function, *word, offset as usize)?, base)
                || function.layout.inst_block(load) != Some(input.deopt)
                || !dom.dominates(load, *store, &function.layout)
            {
                return None;
            }
        }
    }
    starts.is_empty().then_some(())
}

fn canonical_input_block(function: &Function, block: Block) -> bool {
    function.layout.block_insts(block).all(|inst| {
        matches!(
            function.dfg.insts[inst].opcode(),
            Opcode::Iconst
                | Opcode::Load
                | Opcode::Band
                | Opcode::Icmp
                | Opcode::Sshr
                | Opcode::Brif
                | Opcode::Jump
        )
    })
}

fn small_word_branch(function: &Function, branch: Inst, word: Value) -> Option<[Block; 2]> {
    let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else {
        return None;
    };
    let InstructionData::IntCompare {
        opcode: Opcode::Icmp,
        cond: IntCC::Equal,
        args,
    } = function.dfg.insts[definition(function, arg)?]
    else {
        return None;
    };
    if constant(function, args[1]) != Some(dreamvm_term::fixnum::SMALL_TAG) {
        return None;
    }
    let InstructionData::Binary {
        opcode: Opcode::Band,
        args,
    } = function.dfg.insts[definition(function, args[0])?]
    else {
        return None;
    };
    if !same(function, args[0], word)
        || constant(function, args[1]) != Some(dreamvm_term::fixnum::TAG_MASK)
    {
        return None;
    }
    Some(blocks.map(|edge| edge.block(&function.dfg.value_lists)))
}

/// A successor poll may split the source block before callback emission. Close
/// that exact interrupt and reduction chain, including its only accepted edge.
fn scalar_source_poll(
    draft: &IntegerBodyDraft,
    module: &DreamModule,
    params: &[Value],
    source: InstructionSource,
    target_load: Inst,
    cfg: &ControlFlowGraph,
    dom: &DominatorTree,
) -> Option<Option<Block>> {
    let function = &draft.context.func;
    let source_block = *draft.source_blocks.get(&source.offset.index())?;
    let emission_block = function.layout.inst_block(target_load)?;
    let requires_poll = draft
        .execution
        .iter()
        .flat_map(|ir| ir.instructions())
        .any(|node| {
            node.source.function == source.function
                && node.source.offset.index().checked_add(1) == Some(source.offset.index())
                && matches!(
                    module.instructions.get(node.source.offset.index()),
                    Some(
                        dreamvm_ir::Instruction::CallExt { .. }
                            | dreamvm_ir::Instruction::BsStartMatch3 { .. }
                            | dreamvm_ir::Instruction::BsStartMatch4 { .. }
                            | dreamvm_ir::Instruction::BsMatch { .. }
                    )
                )
        });
    if !dom.dominates(source_block, target_load, &function.layout) {
        return None;
    }
    if emission_block == source_block {
        return (!requires_poll).then_some(None);
    }
    if !requires_poll {
        return None;
    }
    let poll_exit = |kind| {
        let mut exits = draft
            .exits
            .iter()
            .filter(|exit| exit.source == source && exit.exit as u32 == kind);
        let block = exits.next()?.block;
        exits.next().is_none().then_some(block)
    };
    let interrupt = poll_exit(2)?;
    let yield_block = poll_exit(1)?;
    let first = function.layout.last_inst(source_block)?;
    let InstructionData::Brif {
        arg: interrupted,
        blocks: first_edges,
        ..
    } = function.dfg.insts[first]
    else {
        return None;
    };
    let after_interrupt = first_edges[1].block(&function.dfg.value_lists);
    if first_edges[0].block(&function.dfg.value_lists) != interrupt
        || cfg
            .pred_iter(after_interrupt)
            .map(|pred| pred.inst)
            .collect::<BTreeSet<_>>()
            != BTreeSet::from([first])
    {
        return None;
    }
    let InstructionData::IntCompare {
        opcode: Opcode::Icmp,
        cond: IntCC::NotEqual,
        args,
    } = function.dfg.insts[definition(function, interrupted)?]
    else {
        return None;
    };
    let atomic = definition(function, args[0])?;
    if !same(function, args[1], params[6])
        || !matches!(function.dfg.insts[atomic], InstructionData::LoadNoOffset {
            opcode: Opcode::AtomicLoad, arg, ..
        } if same(function, arg, params[7]))
        || function.layout.inst_block(atomic) != Some(source_block)
        || !dom.dominates(atomic, first, &function.layout)
    {
        return None;
    }
    let second = function.layout.last_inst(after_interrupt)?;
    let InstructionData::Brif {
        arg: exhausted,
        blocks: second_edges,
        ..
    } = function.dfg.insts[second]
    else {
        return None;
    };
    if !exact_compared_constant(
        function,
        exhausted,
        IntCC::SignedLessThanOrEqual,
        draft.scalar_entries.get(&source_block)?[0],
        0,
    ) || second_edges[0].block(&function.dfg.value_lists) != yield_block
        || second_edges[1].block(&function.dfg.value_lists) != emission_block
        || cfg
            .pred_iter(emission_block)
            .map(|pred| pred.inst)
            .collect::<BTreeSet<_>>()
            != BTreeSet::from([second])
        || function.layout.block_insts(source_block).any(|inst| {
            let opcode = function.dfg.insts[inst].opcode();
            inst != atomic && (opcode.is_call() || opcode.can_load() || opcode.can_store())
        })
        || function.layout.block_insts(after_interrupt).any(|inst| {
            let opcode = function.dfg.insts[inst].opcode();
            opcode.is_call() || opcode.can_load() || opcode.can_store()
        })
    {
        return None;
    }
    Some(Some(after_interrupt))
}

/// Qualify the source-bound callback shape. The returned instruction sets are
/// consumed by the body's complete call and memory inventories; this check
/// alone grants no execution authority.
fn scalar_binary_calls(
    draft: &IntegerBodyDraft,
    module: &DreamModule,
) -> Option<ScalarBinaryMemory> {
    use crate::execution_word_lowering::entry_adapter::ScalarBinaryTarget;
    let function = &draft.context.func;
    let entry = function.layout.blocks().next()?;
    let params = function.dfg.block_params(entry);
    if params.len() != 13 {
        return None;
    }
    let cfg = ControlFlowGraph::with_function(function);
    let dom = DominatorTree::with_function(function, &cfg);
    let mut reachable = BTreeSet::new();
    let mut pending = vec![entry];
    while let Some(block) = pending.pop() {
        if reachable.insert(block) {
            pending.extend(cfg.succ_iter(block));
        }
    }
    let mut sources = BTreeSet::new();
    let mut calls = BTreeSet::new();
    let mut reads = BTreeSet::new();
    // FunctionBuilder's pre-instruction X capture is the existing lowering
    // authority for register identity. Audit the actual guard-edge SSA
    // transport against it, without treating the callback's own receipt as
    // that authority or claiming to reprove ordinary integer lowering.
    if !draft.source_x_entries.keys().eq(draft.source_blocks.keys()) {
        return None;
    }
    for (ordinal, emission) in draft.scalar_binary.iter().enumerate() {
        let row = &emission.row;
        let source = row.source();
        let original = if row.is_fused_start_and_match() {
            dreamvm_interp::NativeScalarBinarySite::fused_from_module(module, source)?
        } else {
            dreamvm_interp::NativeScalarBinarySite::from_module(module, source)?
        };
        let source_block = *draft.source_blocks.get(&source.offset.index())?;
        let source_x = draft.source_x_entries.get(&source.offset.index())?;
        let after_interrupt = scalar_source_poll(
            draft,
            module,
            params,
            source,
            emission.target_load,
            &cfg,
            &dom,
        )?;
        let emission_block = function.layout.inst_block(emission.target_load)?;
        if !sources.insert(source.offset.index())
            || original.source_x() != row.source_x()
            || original.destinations() != row.destinations()
            || original.command_count() != row.command_count()
            || original.successor() != row.successor()
            || original.failure() != row.failure()
            || dreamvm_interp::StandardCost::cost(module.instructions.get(source.offset.index())?)
                != 0
            || !matches!(
                draft.semantic_site(source)?.reachability,
                InstructionReachability::Reachable(_)
            )
            || !reachable.contains(&source_block)
            || draft.debits.iter().any(|debit| debit.source == source)
            || draft
                .forwardings
                .iter()
                .any(|forwarding| forwarding.source == source)
            || !calls.insert(emission.call)
        {
            return None;
        }
        let target = *function.dfg.inst_results(emission.target_load).first()?;
        if !same(
            function,
            loaded(
                function,
                target,
                offset_of!(CodePrefix, scalar_binary_target),
            )?,
            params[11],
        ) {
            return None;
        }
        if !reads.insert(emission.target_load) {
            return None;
        }
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[emission.target_guard]
        else {
            return None;
        };
        if !compared_constant(function, arg, IntCC::NotEqual, target, 0)
            || function.layout.inst_block(emission.target_guard) != Some(emission_block)
            || function
                .layout
                .last_inst(function.layout.inst_block(emission.target_guard)?)
                != Some(emission.target_guard)
            || blocks[1].block(&function.dfg.value_lists) != emission.fallback
        {
            return None;
        }
        let target_block = blocks[0].block(&function.dfg.value_lists);
        let mut fields = Vec::new();
        for (inst, offset) in [
            (
                emission.callback_load,
                offset_of!(ScalarBinaryTarget, callback),
            ),
            (
                emission.context_load,
                offset_of!(ScalarBinaryTarget, context),
            ),
            (
                emission.scratch_load,
                offset_of!(ScalarBinaryTarget, scratch),
            ),
        ] {
            let value = *function.dfg.inst_results(inst).first()?;
            if !same(function, loaded(function, value, offset)?, target)
                || !parent_guard(function, &cfg, &dom, emission.target_guard, inst)
                || !reads.insert(inst)
            {
                return None;
            }
            fields.push(value);
        }
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[emission.valid_guard]
        else {
            return None;
        };
        if blocks[1].block(&function.dfg.value_lists) != emission.incident
            || function.layout.inst_block(emission.valid_guard) != Some(target_block)
            || function
                .layout
                .last_inst(function.layout.inst_block(emission.valid_guard)?)
                != Some(emission.valid_guard)
            || fields
                .iter()
                .any(|value| !compared_constant(function, arg, IntCC::NotEqual, *value, 0))
            || !parent_guard(function, &cfg, &dom, emission.valid_guard, emission.call)
        {
            return None;
        }
        let call_block = blocks[0].block(&function.dfg.value_lists);
        let InstructionData::Brif {
            blocks: source_edges,
            ..
        } = function.dfg.insts[emission.target_guard]
        else {
            return None;
        };
        for (index, value) in emission.source_x.into_iter().enumerate() {
            if function.dfg.value_type(value) != I64 {
                return None;
            }
            let in_target = scalar_flow::edge_value(function, value, call_block, &blocks[0])?;
            let in_emission =
                scalar_flow::edge_value(function, in_target, target_block, &source_edges[0])?;
            let in_source = if let Some(after_interrupt) = after_interrupt {
                let InstructionData::Brif {
                    blocks: second_edges,
                    ..
                } = function.dfg.insts[function.layout.last_inst(after_interrupt)?]
                else {
                    return None;
                };
                let before_yield = scalar_flow::edge_value(
                    function,
                    in_emission,
                    emission_block,
                    &second_edges[1],
                )?;
                let InstructionData::Brif {
                    blocks: first_edges,
                    ..
                } = function.dfg.insts[function.layout.last_inst(source_block)?]
                else {
                    return None;
                };
                scalar_flow::edge_value(function, before_yield, after_interrupt, &first_edges[1])?
            } else {
                in_emission
            };
            if !same(function, in_source, source_x[index]) {
                return None;
            }
            match function
                .dfg
                .value_def(function.dfg.resolve_aliases(in_source))
            {
                ValueDef::Result(inst, _)
                    if dom.dominates(inst, emission.target_load, &function.layout) => {}
                ValueDef::Param(block, _)
                    if dom.dominates(block, emission.target_load, &function.layout) => {}
                _ => return None,
            }
        }
        let InstructionData::CallIndirect {
            opcode: Opcode::CallIndirect,
            sig_ref,
            ..
        } = function.dfg.insts[emission.call]
        else {
            return None;
        };
        let sig = &function.dfg.signatures[sig_ref];
        let args = function.dfg.inst_args(emission.call);
        if sig.params != [AbiParam::new(I64); 4]
            || sig.returns != [AbiParam::new(I32)]
            || sig.call_conv != CallConv::SystemV
            || args.len() != 5
            || !same(function, args[0], fields[0])
            || !same(function, args[1], fields[1])
            || constant(function, args[2]) != Some(ordinal as u64)
            || !same(function, args[3], emission.input)
            || !same(function, args[4], fields[2])
            || !same(
                function,
                emission.input,
                emission.source_x[usize::from(row.source_x())],
            )
        {
            return None;
        }
        let status = *function.dfg.inst_results(emission.call).first()?;
        for (index, branch) in emission.status_branches.iter().enumerate() {
            let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[*branch] else {
                return None;
            };
            let target = match index {
                0 => emission.success,
                1 => emission.mismatch,
                _ => emission.fallback,
            };
            let other = if index < 2 {
                function
                    .layout
                    .inst_block(emission.status_branches[index + 1])?
            } else {
                emission.incident
            };
            if !exact_compared_constant(function, arg, IntCC::Equal, status, index as u64)
                || function
                    .layout
                    .last_inst(function.layout.inst_block(*branch)?)
                    != Some(*branch)
                || blocks[0].block(&function.dfg.value_lists) != target
                || blocks[1].block(&function.dfg.value_lists) != other
                || (index == 0
                    && function.layout.inst_block(*branch)
                        != function.layout.inst_block(emission.call))
            {
                return None;
            }
        }
        let call_block = function.layout.inst_block(emission.call)?;
        if function.layout.last_inst(call_block) != Some(emission.status_branches[0])
            || function
                .layout
                .block_insts(call_block)
                .skip_while(|inst| *inst != emission.call)
                .skip(1)
                .any(|inst| {
                    inst != emission.status_branches[0]
                        && (function.dfg.insts[inst].opcode().is_call()
                            || function.dfg.insts[inst].opcode().can_load()
                            || function.dfg.insts[inst].opcode().can_store()
                            || function.dfg.insts[inst].opcode().is_branch())
                })
        {
            return None;
        }
        for pair in emission.status_branches.windows(2) {
            let block = function.layout.inst_block(pair[1])?;
            if cfg
                .pred_iter(block)
                .map(|pred| pred.inst)
                .collect::<BTreeSet<_>>()
                != BTreeSet::from([pair[0]])
                || function.layout.block_insts(block).any(|inst| {
                    let opcode = function.dfg.insts[inst].opcode();
                    opcode.is_call() || opcode.can_load() || opcode.can_store()
                })
            {
                return None;
            }
        }
        for (block, branch) in [
            (emission.success, emission.status_branches[0]),
            (emission.mismatch, emission.status_branches[1]),
        ] {
            if cfg.pred_iter(block).any(|pred| pred.inst != branch) {
                return None;
            }
        }
        let fallback_edges: BTreeSet<_> = cfg
            .pred_iter(emission.fallback)
            .map(|pred| pred.inst)
            .collect();
        if fallback_edges
            != [emission.target_guard, emission.status_branches[2]]
                .into_iter()
                .collect()
        {
            return None;
        }
        let mut incident_edges: BTreeSet<_> = [emission.valid_guard, emission.status_branches[2]]
            .into_iter()
            .collect();
        if row.failure().is_none() {
            incident_edges.insert(emission.mismatch_jump);
        }
        if cfg
            .pred_iter(emission.incident)
            .map(|pred| pred.inst)
            .collect::<BTreeSet<_>>()
            != incident_edges
        {
            return None;
        }
        if emission.results.len() != row.destinations().len().checked_sub(1)? {
            return None;
        }
        for (index, ((destination, inst, value), expected)) in emission
            .results
            .iter()
            .zip(row.destinations().iter().skip(1))
            .enumerate()
        {
            if destination != expected
                || definition(function, *value) != Some(*inst)
                || !same(function, loaded(function, *value, index * 8)?, fields[2])
                || function.layout.inst_block(*inst) != Some(emission.success)
                || !parent_guard(function, &cfg, &dom, emission.status_branches[0], *inst)
                || !reads.insert(*inst)
            {
                return None;
            }
        }
        if !function
            .layout
            .block_insts(emission.success)
            .filter(|inst| function.dfg.insts[*inst].opcode().can_load())
            .eq(emission.results.iter().map(|(_, inst, _)| *inst))
        {
            return None;
        }
        if function.layout.last_inst(emission.success) != Some(emission.success_jump)
            || function.layout.last_inst(emission.mismatch) != Some(emission.mismatch_jump)
            || function.layout.block_insts(emission.mismatch).any(|inst| {
                inst != emission.mismatch_jump && {
                    let opcode = function.dfg.insts[inst].opcode();
                    opcode.is_call()
                        || opcode.can_load()
                        || opcode.can_store()
                        || opcode.is_branch()
                }
            })
        {
            return None;
        }
        let normal = draft
            .execution
            .iter()
            .flat_map(|ir| ir.instructions())
            .find(|node| {
                node.source.function == source.function
                    && node.source.offset.index() == row.successor()
            })?;
        for exit in [1, 2] {
            if !draft
                .exits
                .iter()
                .any(|record| record.source == normal.source && record.exit as u32 == exit)
            {
                return None;
            }
        }
        let InstructionData::Jump { destination, .. } = &function.dfg.insts[emission.success_jump]
        else {
            return None;
        };
        let successor = *draft.source_blocks.get(&row.successor())?;
        if destination.block(&function.dfg.value_lists) != successor {
            return None;
        }
        let successor_x = emission.successor_x?;
        let canonical_successor = draft.source_x_entries.get(&row.successor())?;
        for (index, value) in successor_x.iter().enumerate() {
            if !same(function, *value, canonical_successor[index]) {
                return None;
            }
            let mut expected = emission.source_x[index];
            for (output, register) in row.destinations().iter().enumerate() {
                if *register == Register::X(index as u16) {
                    expected = if output == 0 {
                        emission.input
                    } else {
                        emission.results[output - 1].2
                    };
                }
            }
            let actual = scalar_flow::edge_value(function, *value, successor, destination)?;
            if !same(function, actual, expected) {
                return None;
            }
        }
        let InstructionData::Jump { destination, .. } = &function.dfg.insts[emission.mismatch_jump]
        else {
            return None;
        };
        if let Some(failure) = row.failure() {
            let block = *draft.source_blocks.get(&failure)?;
            if destination.block(&function.dfg.value_lists) != block {
                return None;
            }
            let canonical_failure = draft.source_x_entries.get(&failure)?;
            for (index, value) in emission.failure_x?.iter().enumerate() {
                if !same(function, *value, canonical_failure[index]) {
                    return None;
                }
                let actual = scalar_flow::edge_value(function, *value, block, destination)?;
                if !same(function, actual, emission.source_x[index]) {
                    return None;
                }
            }
        } else if destination.block(&function.dfg.value_lists) != emission.incident {
            return None;
        }
        // The cold exits publish the original X values on every incoming
        // edge, including the post-callback incident edge.
        for (block, kind) in [(emission.fallback, 3), (emission.incident, 5)] {
            let exit = draft.exits.iter().find(|exit| {
                exit.block == block && exit.source == source && exit.exit as u32 == kind
            })?;
            for (location, store, word) in &exit.term_stores {
                let dreamvm_native_statepoint::StatepointLocation::RunningXBank { index } =
                    location.location
                else {
                    continue;
                };
                let InstructionData::Store {
                    opcode: Opcode::Store,
                    args,
                    ..
                } = function.dfg.insts[*store]
                else {
                    return None;
                };
                if !same(function, args[0], *word) {
                    return None;
                }
                let original = emission.source_x[usize::from(index)];
                for pred in cfg.pred_iter(block) {
                    let actual = match &function.dfg.insts[pred.inst] {
                        InstructionData::Brif { blocks, .. } => {
                            let edge = blocks
                                .iter()
                                .find(|edge| edge.block(&function.dfg.value_lists) == block)?;
                            scalar_flow::edge_value(function, *word, block, edge)?
                        }
                        InstructionData::Jump { destination, .. }
                            if destination.block(&function.dfg.value_lists) == block =>
                        {
                            scalar_flow::edge_value(function, *word, block, destination)?
                        }
                        _ => return None,
                    };
                    if !same(function, actual, original) {
                        return None;
                    }
                }
            }
        }
        // No call, store, poll or second branch can intervene between a
        // committed result and its register transfer.
        if function.layout.block_insts(emission.success).any(|inst| {
            inst != emission.success_jump
                && !emission.results.iter().any(|(_, load, _)| *load == inst)
                && (function.dfg.insts[inst].opcode().is_call()
                    || function.dfg.insts[inst].opcode().can_store()
                    || function.dfg.insts[inst].opcode().can_load()
                    || function.dfg.insts[inst].opcode().is_branch())
        }) {
            return None;
        }
    }
    Some(ScalarBinaryMemory { calls, reads })
}

#[cfg(test)]
pub(crate) fn verify_body(
    draft: &IntegerBodyDraft,
    identity: NativeFunctionIdentity,
) -> Option<VerifiedIntegerMachineChildClif> {
    verify_body_inner(draft, identity, None)
}

pub(crate) fn verify_body_with_module(
    draft: &IntegerBodyDraft,
    identity: NativeFunctionIdentity,
    module: &DreamModule,
) -> Option<VerifiedIntegerMachineChildClif> {
    verify_body_inner(draft, identity, Some(module))
}

fn verify_body_inner(
    draft: &IntegerBodyDraft,
    identity: NativeFunctionIdentity,
    module: Option<&DreamModule>,
) -> Option<VerifiedIntegerMachineChildClif> {
    // GlobalValueData::Load and stack-limit lowering can introduce implicit
    // backend memory operations outside the instruction memory inventory.
    // This closed producer needs neither mechanism.
    if !draft.context.func.global_values.is_empty()
        || draft.context.func.stack_limit.is_some()
        || !draft.context.func.sized_stack_slots.is_empty()
        || !draft.context.func.dynamic_stack_slots.is_empty()
    {
        return None;
    }
    verify_effect_inventory(&draft.context.func)?;
    draft.before_instruction_schema().ok()?;
    let scalar_binary = match (module, draft.scalar_binary.is_empty()) {
        (Some(module), _) => Some(scalar_binary_calls(draft, module)?),
        (None, true) => None,
        (None, false) => return None,
    };
    let function = &draft.context.func;
    let entry_block = function.layout.blocks().next()?;
    let params = function.dfg.block_params(entry_block);
    if params.len() != 13
        || identity.role() != NativeFunctionRole::ExecutionWordIntegerBody
        || function.signature.params != [AbiParam::new(I64); 13]
        || function.signature.returns != [AbiParam::new(I32)]
        || function.signature.call_conv != CallConv::SystemV
    {
        return None;
    }
    let InstructionData::Brif {
        arg: bounded,
        blocks,
        ..
    } = function.dfg.insts[function.layout.last_inst(entry_block)?]
    else {
        return None;
    };
    let InstructionData::Binary {
        opcode: Opcode::Band,
        args: structural,
    } = function.dfg.insts[definition(function, bounded)?]
    else {
        return None;
    };
    let capacity = definition(function, structural[0])?;
    if !matches!(function.dfg.insts[capacity], InstructionData::IntCompare { opcode: Opcode::Icmp, cond: IntCC::UnsignedLessThanOrEqual, args }
        if same(function, args[0], params[3]) && constant(function, args[1]) == Some(1 << 20))
        || !comparison(
            function,
            structural[1],
            IntCC::UnsignedLessThanOrEqual,
            params[9],
            params[3],
        )
        || blocks[1].block(&function.dfg.value_lists) != draft.refusal.block
    {
        return None;
    }
    let mut external = draft
        .execution
        .iter()
        .flat_map(|ir| ir.instructions())
        .flat_map(|node| {
            node.actions()
                .iter()
                .filter_map(move |action| match &action.kind {
                    ControlFlowEdgeKind::CallReturn {
                        target: CallTarget::External { target },
                    } => Some((node.source, target.arity, false)),
                    ControlFlowEdgeKind::TailTransfer {
                        target: CallTarget::External { target },
                    } => Some((node.source, target.arity, true)),
                    _ => None,
                })
        });
    let expected = match (external.next(), external.next()) {
        (Some((source, arity, false)), None) if (1..=2).contains(&arity) => Some((source, arity)),
        _ => None,
    };
    let mut calls = inventory(function).filter(|(inst, _)| {
        if scalar_binary
            .as_ref()
            .is_some_and(|binary| binary.calls.contains(inst))
        {
            return false;
        }
        let _ = inst;
        true
    });
    let call = calls.next();
    if calls.next().is_some() {
        return None;
    }
    let mut returns: BTreeSet<_> = draft
        .exits
        .iter()
        .filter_map(|exit| function.layout.last_inst(exit.block))
        .collect();
    for exit in &draft.exits {
        let inst = function.layout.last_inst(exit.block)?;
        if function.dfg.insts[inst].opcode() != Opcode::Return
            || function.dfg.inst_args(inst).len() != 1
            || constant(function, function.dfg.inst_args(inst)[0]) != Some(exit.exit as u64)
        {
            return None;
        }
    }
    let refused = function.layout.last_inst(draft.refusal.block)?;
    if function.dfg.insts[refused].opcode() != Opcode::Return
        || function.dfg.inst_args(refused).len() != 1
        || constant(function, function.dfg.inst_args(refused)[0]) != Some(4)
    {
        return None;
    }
    returns.insert(refused);
    let defensive = function.layout.last_inst(draft.defensive_refusal.block)?;
    if function.dfg.insts[defensive].opcode() != Opcode::Return
        || function.dfg.inst_args(defensive).len() != 1
        || constant(function, function.dfg.inst_args(defensive)[0]) != Some(4)
    {
        return None;
    }
    returns.insert(defensive);
    // No executed debit, call or non-refusal publication may flow into the
    // ordinary input-eligibility refusal. Late failures use the marker block.
    let cfg = ControlFlowGraph::with_function(function);
    let fresh = verify_refusal_frontier(draft, params, &cfg)?;
    verify_canonical_inputs(draft, identity, params, &cfg, fresh)?;
    let mut pending = Vec::new();
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        let op = function.dfg.insts[inst].opcode();
        if op.can_store()
            || op.is_call()
            || draft.debits.iter().any(|debit| debit.instruction == inst)
            || draft
                .forwardings
                .iter()
                .any(|forwarding| forwarding.debit == inst)
        {
            let block = function.layout.inst_block(inst)?;
            if block != draft.refusal.block && block != draft.defensive_refusal.block {
                pending.push(block);
            }
        }
    }
    let mut visited = BTreeSet::new();
    while let Some(block) = pending.pop() {
        if block == draft.refusal.block {
            return None;
        }
        if visited.insert(block) {
            pending.extend(cfg.succ_iter(block));
        }
    }
    let mut child_memory = None;
    let forwarding = forwarding_reads(draft, params)?;
    match (expected, call) {
        (None, None) => {}
        (Some((source, _)), None)
            if draft
                .forwardings
                .iter()
                .any(|forwarding| forwarding.source == source) => {}
        (Some((source, arity)), Some((call, Opcode::CallIndirect))) => {
            let (escaped, memory) = verify_call(draft, function, params, source, arity, call)?;
            returns.insert(escaped);
            child_memory = Some(memory);
        }
        _ => return None,
    }
    let bounded_pops = scalar_flow::verify(draft, params, child_memory.as_ref())?;
    verify_body_memory(
        draft,
        params,
        child_memory.as_ref(),
        &bounded_pops,
        &forwarding,
        scalar_binary.as_ref(),
    )?;
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        if function.dfg.insts[inst].opcode() == Opcode::Return && !returns.contains(&inst) {
            return None;
        }
    }
    Some(VerifiedIntegerMachineChildClif {
        identity,
        stencil: stencil_digest(function),
    })
}

fn verify_call(
    draft: &IntegerBodyDraft,
    function: &Function,
    params: &[Value],
    source: InstructionSource,
    arity: u32,
    call: Inst,
) -> Option<(Inst, ChildMemory)> {
    // Detached instructions are part of the inventory, but have no CFG
    // position on which a dominance query can operate.
    function.layout.inst_block(call)?;
    let cfg = ControlFlowGraph::with_function(function);
    let dom = DominatorTree::with_function(function, &cfg);
    if !dom.dominates(function.layout.blocks().next()?, call, &function.layout) {
        return None;
    }
    let fallback = draft
        .exits
        .iter()
        .find(|exit| exit.source == source && exit.exit as u32 == 3)?;
    let fallback_return = function.layout.last_inst(fallback.block)?;
    if function.dfg.insts[fallback_return].opcode() != Opcode::Return
        || function
            .dfg
            .inst_args(fallback_return)
            .first()
            .and_then(|value| constant(function, *value))
            != Some(3)
    {
        return None;
    }
    let successor =
        draft
            .semantic_site(source)?
            .actions()
            .iter()
            .find_map(|action| match action.kind {
                ControlFlowEdgeKind::CallReturn {
                    target: CallTarget::External { .. },
                } => action.target.map(|target| target.source()),
                _ => None,
            })?;
    if successor.function != source.function
        || successor.offset.index() != source.offset.index().checked_add(1)?
    {
        return None;
    }
    let InstructionData::CallIndirect {
        opcode: Opcode::CallIndirect,
        sig_ref,
        ..
    } = function.dfg.insts[call]
    else {
        return None;
    };
    let signature = &function.dfg.signatures[sig_ref];
    if signature.params != [AbiParam::new(I64); 13]
        || signature.returns != [AbiParam::new(I32)]
        || signature.call_conv != CallConv::SystemV
    {
        return None;
    }
    let args = function.dfg.inst_args(call);
    if args.len() != 14 || !same(function, args[11], params[10]) {
        return None;
    }
    let target = loaded(
        function,
        args[0],
        offset_of!(MachineChildTarget<'static>, body),
    )?;
    if !same(
        function,
        loaded(function, target, offset_of!(CodePrefix, target))?,
        params[11],
    ) {
        return None;
    }
    if !same(
        function,
        loaded(
            function,
            args[12],
            offset_of!(MachineChildTarget<'static>, code),
        )?,
        target,
    ) {
        return None;
    }
    let child = args[13];
    if !same(
        function,
        loaded(function, child, offset_of!(FramePrefix, child))?,
        params[12],
    ) {
        return None;
    }
    let call_block = function.layout.inst_block(call)?;
    // The admission slice is a straight chain from the original unpaid site.
    // Every side exit is the same before-instruction fallback; no other edge
    // may enter after a guard, or carry mutation into an unpaid refusal.
    let start = draft
        .publications
        .iter()
        .find(|site| site.source == source)?
        .resume_target;
    let mut admission = BTreeSet::new();
    let mut current_block = call_block;
    loop {
        if !admission.insert(current_block) {
            return None;
        }
        if current_block == start {
            break;
        }
        let mut predecessors = cfg.pred_iter(current_block);
        let predecessor = predecessors.next()?;
        if predecessors.next().is_some() {
            return None;
        }
        let InstructionData::Brif { blocks, .. } = function.dfg.insts[predecessor.inst] else {
            return None;
        };
        if blocks[0].block(&function.dfg.value_lists) != current_block
            || blocks[1].block(&function.dfg.value_lists) != fallback.block
        {
            return None;
        }
        current_block = predecessor.block;
    }
    let mut values = function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .flat_map(|inst| function.dfg.inst_results(inst).iter().copied());
    let receipt = values.find(|value| {
        loaded(function, *value, offset_of!(FramePrefix, receipt))
            .is_some_and(|base| same(function, base, params[12]))
    })?;
    let field = |offset| {
        function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .flat_map(|inst| function.dfg.inst_results(inst).iter().copied())
            .find(|value| {
                loaded(function, *value, offset).is_some_and(|base| same(function, base, target))
            })
    };
    let epoch = field(offset_of!(MachineChildTarget<'static>, epoch))?;
    let callee_epoch = field(offset_of!(MachineChildTarget<'static>, callee_epoch))?;
    let callee_interrupt = field(offset_of!(MachineChildTarget<'static>, callee_interrupt))?;
    let view = field(offset_of!(MachineChildTarget<'static>, view))?;
    let debit = field(offset_of!(MachineChildTarget<'static>, debit))?;
    let child_field = |offset| {
        function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .flat_map(|inst| function.dfg.inst_results(inst).iter().copied())
            .find(|value| {
                loaded(function, *value, offset).is_some_and(|base| same(function, base, child))
            })
    };
    let x = child_field(offset_of!(FramePrefix, x))?;
    let y = child_field(offset_of!(FramePrefix, y))?;
    let parents = child_field(offset_of!(FramePrefix, parents))?;
    let metadata = child_field(offset_of!(FramePrefix, metadata))?;
    let capacity = child_field(offset_of!(FramePrefix, parent_capacity))?;
    let paid = last_store(function, call, metadata, 0)?.1;
    let ValueDef::Result(debit_inst, _) = function.dfg.value_def(paid) else {
        return None;
    };
    let InstructionData::Binary {
        opcode: Opcode::Isub,
        args: debit_args,
    } = function.dfg.insts[debit_inst]
    else {
        return None;
    };
    if !same(function, debit_args[1], debit)
        || function.layout.inst_block(debit_inst) != Some(call_block)
    {
        return None;
    }
    let original_remaining = fallback.scalar_stores.iter().find_map(|(offset, inst)| {
        if *offset != 0 {
            return None;
        }
        match function.dfg.insts[*inst] {
            InstructionData::Store { args, .. } => Some(args[0]),
            _ => None,
        }
    })?;
    if !same(function, debit_args[0], original_remaining) {
        return None;
    }
    // The private target receives the exact values the public adapter would
    // read after header admission. This check binds all thirteen arguments,
    // including context pointers and the already charged budget.
    for (actual, expected) in [
        (args[1], x),
        (args[2], y),
        (args[3], parents),
        (args[4], capacity),
        (args[5], metadata),
        (args[6], paid),
        (args[7], callee_epoch),
        (args[8], callee_interrupt),
        (args[11], params[10]),
        (args[13], child),
    ] {
        if !same(function, actual, expected) {
            return None;
        }
    }
    if constant(function, args[9]) != Some(0) || constant(function, args[10]) != Some(0) {
        return None;
    }
    let guard = |condition, left, right, immediate| {
        has_guard(
            function,
            &cfg,
            &dom,
            call,
            fallback.block,
            condition,
            left,
            right,
            immediate,
        )
    };
    let entered_state = function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .flat_map(|inst| function.dfg.inst_results(inst).iter().copied())
        .find(|value| {
            loaded(function, *value, offset_of!(MachineChildReceipt, entered))
                .is_some_and(|base| same(function, base, receipt))
        })?;
    let entered_load = definition(function, entered_state)?;
    if !guard(IntCC::Equal, entered_state, None, Some(0))
        || !dom.dominates(entered_load, call, &function.layout)
        || cycle_bypasses(
            function,
            &cfg,
            call,
            function.layout.inst_block(entered_load)?,
        )
    {
        return None;
    }
    for value in [
        target,
        child,
        receipt,
        args[0],
        args[12],
        view,
        debit,
        x,
        y,
        metadata,
        callee_interrupt,
    ] {
        if !guard(IntCC::NotEqual, value, None, Some(0)) {
            return None;
        }
    }
    for (offset, expected) in [
        (offset_of!(MachineChildTarget<'static>, kind), 1),
        (
            offset_of!(MachineChildTarget<'static>, source),
            source.offset.index().checked_add(1)? as u64,
        ),
        (
            offset_of!(MachineChildTarget<'static>, successor),
            successor.offset.index().checked_add(1)? as u64,
        ),
    ] {
        if !guard(IntCC::Equal, field(offset)?, None, Some(expected)) {
            return None;
        }
    }
    if !guard(IntCC::Equal, epoch, Some(params[6]), None)
        || !guard(
            IntCC::UnsignedLessThanOrEqual,
            debit,
            None,
            Some(i32::MAX as u64),
        )
        || !guard(IntCC::SignedGreaterThan, debit_args[0], Some(debit), None)
        || !guard(
            IntCC::UnsignedLessThanOrEqual,
            capacity,
            None,
            Some(1 << 20),
        )
    {
        return None;
    }
    // Both the comparison and its read must execute on every dynamic call.
    // A loop-local comparison of a hoisted read is not a current epoch check.
    let _current = function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .find_map(|inst| {
            let InstructionData::LoadNoOffset {
                opcode: Opcode::AtomicLoad,
                arg,
                ..
            } = function.dfg.insts[inst]
            else {
                return None;
            };
            let value = *function.dfg.inst_results(inst).first()?;
            (same(function, arg, params[7])
                && function.dfg.value_type(value) == I64
                && dom.dominates(inst, call, &function.layout)
                && !cycle_bypasses(function, &cfg, call, function.layout.inst_block(inst)?)
                && guard(IntCC::Equal, value, Some(epoch), None))
            .then_some(value)
        })?;
    let (callee_interrupt_load, _callee_current) = function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .find_map(|inst| {
            let InstructionData::LoadNoOffset {
                opcode: Opcode::AtomicLoad,
                arg,
                ..
            } = function.dfg.insts[inst]
            else {
                return None;
            };
            let value = *function.dfg.inst_results(inst).first()?;
            (same(function, arg, callee_interrupt)
                && has_guard(
                    function,
                    &cfg,
                    &dom,
                    inst,
                    fallback.block,
                    IntCC::NotEqual,
                    callee_interrupt,
                    None,
                    Some(0),
                )
                && function.dfg.value_type(value) == I64
                && dom.dominates(inst, call, &function.layout)
                && !cycle_bypasses(function, &cfg, call, function.layout.inst_block(inst)?)
                && guard(IntCC::Equal, value, Some(callee_epoch), None))
            .then_some((inst, value))
        })?;
    // Presence must precede dereferencing optional contexts, rather than only
    // dominate the eventual call. Inspect detached loads as well.
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        if let InstructionData::Load { arg, .. } = function.dfg.insts[inst] {
            for optional in [target, child, receipt, args[12], x, y, metadata] {
                if same(function, arg, optional)
                    && !has_guard(
                        function,
                        &cfg,
                        &dom,
                        inst,
                        fallback.block,
                        IntCC::NotEqual,
                        optional,
                        None,
                        Some(0),
                    )
                {
                    return None;
                }
            }
        }
    }
    let nested = function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
        .flat_map(|inst| function.dfg.inst_results(inst).iter().copied())
        .find(|value| {
            loaded(function, *value, offset_of!(CodePrefix, target))
                .is_some_and(|base| same(function, base, args[12]))
        })?;
    if !guard(IntCC::Equal, nested, None, Some(0)) {
        return None;
    }
    for (child_base, parent_base) in [(x, params[0]), (y, params[1]), (metadata, params[4])] {
        if !guard(IntCC::NotEqual, child_base, Some(parent_base), None) {
            return None;
        }
    }
    let writes = std::cell::RefCell::new(BTreeSet::new());
    let expected_store = |base, offset, expected| {
        last_store(function, call, base, offset).is_some_and(|(inst, value)| {
            if !same(function, value, expected) {
                return false;
            }
            writes.borrow_mut().insert(inst);
            true
        })
    };
    let immediate_store = |base, offset, expected| {
        last_store(function, call, base, offset).is_some_and(|(inst, value)| {
            if constant(function, value) != Some(expected) {
                return false;
            }
            writes.borrow_mut().insert(inst);
            true
        })
    };
    for (offset, expected) in [
        (offset_of!(FramePrefix, reductions), paid),
        (offset_of!(FramePrefix, observed_interrupt), callee_epoch),
    ] {
        if !expected_store(child, offset, expected) {
            return None;
        }
    }
    for offset in [
        offset_of!(FramePrefix, resume),
        offset_of!(FramePrefix, parent_count),
    ] {
        if !immediate_store(child, offset, 0) {
            return None;
        }
    }
    if !expected_store(metadata, 0, paid)
        || !expected_store(metadata, 8, callee_epoch)
        || !immediate_store(metadata, 16, 0)
        || !immediate_store(metadata, 24, 0)
        || !expected_store(params[4], 0, paid)
        || !expected_store(params[4], 8, params[6])
        || !immediate_store(params[4], 16, source.offset.index().checked_add(1)? as u64)
        || !expected_store(receipt, offset_of!(MachineChildReceipt, view), view)
    {
        return None;
    }
    let original_parents = fallback.scalar_stores.iter().find_map(|(offset, inst)| {
        if *offset != 24 {
            return None;
        }
        match function.dfg.insts[*inst] {
            InstructionData::Store { args, .. } => Some(args[0]),
            _ => None,
        }
    })?;
    if !expected_store(params[4], 24, original_parents) {
        return None;
    }
    let (entered, value) = last_store(
        function,
        call,
        receipt,
        offset_of!(MachineChildReceipt, entered),
    )?;
    if constant(function, value) != Some(1) || function.layout.prev_inst(call) != Some(entered) {
        return None;
    }
    writes.borrow_mut().insert(entered);
    for index in 0..dreamvm_native_statepoint::INTEGER_RUNNING_X_WORDS {
        let (store, actual) = last_store(function, call, x, index * 8)?;
        writes.borrow_mut().insert(store);
        if index < arity as usize {
            let expected = fallback.term_stores.iter().find_map(|(location, _, value)| matches!(location.location, dreamvm_native_statepoint::StatepointLocation::RunningXBank { index: register } if register as usize == index).then_some(*value))?;
            if !same(function, actual, expected) {
                return None;
            }
        } else if constant(function, actual) != Some(dreamvm_term::fixnum::NIL_WORD) {
            return None;
        }
        if !immediate_store(params[0], index * 8, dreamvm_term::fixnum::NIL_WORD) {
            return None;
        }
    }
    let word_proof = dreamvm_term::execution_word_proof();
    let non_value = word_proof.execution_bits(word_proof.non_value());
    let initialized = draft
        .initialization
        .iter()
        .find_map(|proof| proof.at(successor))?;
    let node = draft.semantic_site(successor)?;
    let InstructionReachability::Reachable(state) = node.reachability else {
        return None;
    };
    let frame_words = match state.frame {
        dreamvm_ir::FrameState::NoFrame => 0,
        dreamvm_ir::FrameState::Open { slots } => slots as usize,
    };
    for index in 0..dreamvm_native_statepoint::INTEGER_CURRENT_Y_WORDS {
        if !immediate_store(y, index * 8, non_value) {
            return None;
        }
        if index < frame_words && initialized.contains(Register::Y(index as u16)) {
            let expected = fallback.term_stores.iter().find_map(|(location, _, value)| matches!(location.location, dreamvm_native_statepoint::StatepointLocation::ActivationWordSpill { word, .. } if word as usize == index).then_some(*value))?;
            if !expected_store(params[1], index * 8, expected) {
                return None;
            }
        } else if !immediate_store(params[1], index * 8, dreamvm_term::fixnum::NIL_WORD) {
            return None;
        }
    }
    let mut writes = writes.into_inner();
    let (escaped, status_store, success, returned_reductions) = verify_return(
        function,
        &dom,
        call,
        receipt,
        x,
        metadata,
        params,
        successor,
        draft,
        &mut writes,
    )?;
    Some((
        escaped,
        ChildMemory {
            target,
            code: args[12],
            frame: child,
            receipt,
            x,
            metadata,
            writes,
            guarded: vec![target, child, receipt, args[12], x, y, metadata],
            fallback: fallback.block,
            call,
            debit: debit_inst,
            admission,
            status_store,
            settlement: [success, function.layout.inst_block(escaped)?]
                .into_iter()
                .collect(),
            returned_reductions,
            callee_interrupt_load,
        },
    ))
}

fn defined_after_call(function: &Function, dom: &DominatorTree, call: Inst, value: Value) -> bool {
    let ValueDef::Result(definition, _) =
        function.dfg.value_def(function.dfg.resolve_aliases(value))
    else {
        return false;
    };
    definition != call && dom.dominates(call, definition, &function.layout)
}

fn verify_return(
    function: &Function,
    dom: &DominatorTree,
    call: Inst,
    receipt: Value,
    child_x: Value,
    child_metadata: Value,
    params: &[Value],
    successor: InstructionSource,
    draft: &IntegerBodyDraft,
    writes: &mut BTreeSet<Inst>,
) -> Option<(Inst, Inst, Block, Inst)> {
    let status = *function.dfg.inst_results(call).first()?;
    let block = function.layout.inst_block(call)?;
    let terminal = function.layout.last_inst(block)?;
    let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[terminal] else {
        return None;
    };
    let ValueDef::Result(compare, _) = function.dfg.value_def(arg) else {
        return None;
    };
    if !matches!(function.dfg.insts[compare], InstructionData::IntCompare { opcode: Opcode::Icmp, args, cond: IntCC::Equal } if same(function, args[0], status) && constant(function, args[1]) == Some(0))
    {
        return None;
    }
    let success = blocks[0].block(&function.dfg.value_lists);
    let escape = blocks[1].block(&function.dfg.value_lists);
    let escaped = function.layout.last_inst(escape)?;
    if function.dfg.insts[escaped].opcode() != Opcode::Return
        || function.dfg.inst_args(escaped) != [status]
    {
        return None;
    }
    if function.layout.block_insts(escape).count() != 2 {
        return None;
    }
    let returned = function.layout.last_inst(success)?;
    let InstructionData::Jump { destination, .. } = function.dfg.insts[returned] else {
        return None;
    };
    let publication = draft
        .publications
        .iter()
        .find(|publication| publication.source == successor)?;
    let next = publication.reload_block;
    // Scalar entry witnesses can retain otherwise dead incoming phis here.
    // The scalar-flow consumer qualifies every actual argument on every
    // predecessor edge; continuing state still comes from canonical reloads.
    if destination.block(&function.dfg.value_lists) != next {
        return None;
    }
    let reload = *function
        .dfg
        .inst_results(publication.reload_reductions)
        .first()?;
    if !same(function, loaded(function, reload, 0)?, params[4])
        || function.layout.inst_block(publication.reload_reductions) != Some(next)
    {
        return None;
    }
    let reload = *function
        .dfg
        .inst_results(publication.reload_parent_count)
        .first()?;
    if !same(function, loaded(function, reload, 24)?, params[4])
        || function.layout.inst_block(publication.reload_parent_count) != Some(next)
    {
        return None;
    }
    let (result_store, result) = last_store(function, returned, params[0], 0)?;
    writes.insert(result_store);
    if !same(function, loaded(function, result, 0)?, child_x)
        || !defined_after_call(function, dom, call, result)
    {
        return None;
    }
    let (remaining_store, remaining) = last_store(function, returned, params[4], 0)?;
    writes.insert(remaining_store);
    if !same(function, loaded(function, remaining, 0)?, child_metadata)
        || !defined_after_call(function, dom, call, remaining)
    {
        return None;
    }
    let returned_reductions = definition(function, remaining)?;
    let actual_remaining = remaining;
    let (remaining_store, remaining) = last_store(function, escaped, params[4], 0)?;
    writes.insert(remaining_store);
    if !same(function, loaded(function, remaining, 0)?, child_metadata)
        || !defined_after_call(function, dom, call, remaining)
        || !same(function, remaining, actual_remaining)
    {
        return None;
    }
    let (reset, zero) = last_store(
        function,
        returned,
        receipt,
        offset_of!(MachineChildReceipt, entered),
    )?;
    if constant(function, zero) != Some(0) || function.layout.prev_inst(returned) != Some(reset) {
        return None;
    }
    writes.insert(reset);
    // Status must be the original child's actual result, without a renamed
    // parent Deopt or a synthetic success before the entered receipt settles.
    let scalar_status =
        function
            .layout
            .block_insts(block)
            .find_map(|inst| match function.dfg.insts[inst] {
                InstructionData::Unary {
                    opcode: Opcode::Uextend,
                    arg,
                } if same(function, arg, status) => {
                    function.dfg.inst_results(inst).first().copied()
                }
                _ => None,
            })?;
    let (status_store, stored_status) = last_store(
        function,
        terminal,
        receipt,
        offset_of!(MachineChildReceipt, status),
    )?;
    if !same(function, stored_status, scalar_status) {
        return None;
    }
    writes.insert(status_store);
    Some((escaped, status_store, success, returned_reductions))
}

fn conjunction_contains(
    function: &Function,
    condition: Value,
    predicate: &impl Fn(Value) -> bool,
) -> bool {
    if predicate(condition) {
        return true;
    }
    definition(function, condition).is_some_and(|inst| match function.dfg.insts[inst] {
        InstructionData::Binary {
            opcode: Opcode::Band,
            args,
        } => {
            conjunction_contains(function, args[0], predicate)
                || conjunction_contains(function, args[1], predicate)
        }
        _ => false,
    })
}

fn compared_constant(
    function: &Function,
    condition: Value,
    kind: IntCC,
    left: Value,
    expected: u64,
) -> bool {
    conjunction_contains(function, condition, &|value| {
        definition(function, value).is_some_and(|inst| matches!(function.dfg.insts[inst],
        InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args }
            if cond == kind && same(function, args[0], left) && constant(function, args[1]) == Some(expected)))
    })
}

/// A committed callback outcome and a poll's yield condition must use their
/// comparison directly. A conjunction can suppress a true status or budget.
fn exact_compared_constant(
    function: &Function,
    condition: Value,
    kind: IntCC,
    left: Value,
    expected: u64,
) -> bool {
    definition(function, condition).is_some_and(|inst| {
        matches!(function.dfg.insts[inst], InstructionData::IntCompare {
            opcode: Opcode::Icmp, cond, args,
        } if cond == kind && same(function, args[0], left)
            && constant(function, args[1]) == Some(expected))
    })
}

fn verify_entry_memory(
    function: &Function,
    params: &[Value],
    call: Inst,
    refused: Block,
) -> Option<()> {
    use cranelift_codegen::ir::types::I16;
    use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
    let version =
        crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT.abi_version();
    let entry = function.layout.blocks().next()?;
    let InstructionData::Brif {
        arg: present,
        blocks,
        ..
    } = function.dfg.insts[function.layout.last_inst(entry)?]
    else {
        return None;
    };
    let headers = blocks[0].block(&function.dfg.value_lists);
    if blocks[1].block(&function.dfg.value_lists) != refused {
        return None;
    }
    let InstructionData::Brif {
        arg: valid, blocks, ..
    } = function.dfg.insts[function.layout.last_inst(headers)?]
    else {
        return None;
    };
    let body = blocks[0].block(&function.dfg.value_lists);
    if blocks[1].block(&function.dfg.value_lists) != refused
        || function.layout.inst_block(call) != Some(body)
        || [entry, headers, body, refused]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
            != 4
        || function.layout.blocks().count() != 4
    {
        return None;
    }
    for context in params {
        if !compared_constant(function, present, IntCC::NotEqual, *context, 0) {
            return None;
        }
    }
    let mut header_loads = BTreeSet::new();
    for (address, kind, layout) in [
        (
            params[0],
            AbiKind::RUNTIME_CTX,
            AbiLayout::of::<RuntimePrefix>(),
        ),
        (params[1], AbiKind::CODE_CTX, AbiLayout::of::<CodePrefix>()),
        (
            params[2],
            AbiKind::NATIVE_FRAME,
            AbiLayout::of::<FramePrefix>(),
        ),
    ] {
        let field = |offset: usize, ty| {
            function.layout.block_insts(headers).find_map(|inst| {
                let InstructionData::Load {
                    opcode: Opcode::Load,
                    arg,
                    offset: actual,
                    ..
                } = function.dfg.insts[inst]
                else {
                    return None;
                };
                let value = *function.dfg.inst_results(inst).first()?;
                (same(function, arg, address)
                    && i32::from(actual) == offset as i32
                    && function.dfg.value_type(value) == ty)
                    .then_some((inst, value))
            })
        };
        for (offset, ty, condition, expected) in [
            (
                AbiHeader::magic_offset(),
                I64,
                IntCC::Equal,
                u64::from_le_bytes(ABI_MAGIC),
            ),
            (
                AbiHeader::kind_offset(),
                I32,
                IntCC::Equal,
                u64::from(kind.get()),
            ),
            (
                AbiHeader::version_offset() + AbiVersion::major_offset(),
                I16,
                IntCC::Equal,
                u64::from(version.major()),
            ),
            (
                AbiHeader::version_offset() + AbiVersion::minor_offset(),
                I16,
                IntCC::Equal,
                u64::from(version.minor()),
            ),
            (
                AbiHeader::layout_offset() + AbiLayout::size_offset(),
                I32,
                IntCC::UnsignedGreaterThanOrEqual,
                u64::from(layout.size()),
            ),
            (
                AbiHeader::layout_offset() + AbiLayout::align_offset(),
                I32,
                IntCC::UnsignedGreaterThanOrEqual,
                u64::from(layout.align()),
            ),
        ] {
            let (inst, value) = field(offset, ty)?;
            if !compared_constant(function, valid, condition, value, expected) {
                return None;
            }
            header_loads.insert(inst);
        }
        let (_, align) = field(AbiHeader::layout_offset() + AbiLayout::align_offset(), I32)?;
        let power_of_two = conjunction_contains(function, valid, &|condition| {
            let Some(compare) = definition(function, condition) else {
                return false;
            };
            let InstructionData::IntCompare {
                opcode: Opcode::Icmp,
                cond: IntCC::Equal,
                args,
            } = function.dfg.insts[compare]
            else {
                return false;
            };
            if constant(function, args[1]) != Some(0) {
                return false;
            }
            let Some(bits) = definition(function, args[0]) else {
                return false;
            };
            let InstructionData::Binary {
                opcode: Opcode::Band,
                args,
            } = function.dfg.insts[bits]
            else {
                return false;
            };
            if !same(function, args[0], align) {
                return false;
            }
            let Some(previous) = definition(function, args[1]) else {
                return false;
            };
            matches!(function.dfg.insts[previous], InstructionData::Binary { opcode: Opcode::Iadd, args }
                if same(function, args[0], align) && constant(function, args[1]) == Some(u32::MAX as u64))
        });
        if !power_of_two {
            return None;
        }
    }
    let argument_loads: BTreeSet<_> = function
        .dfg
        .inst_args(call)
        .iter()
        .take(10)
        .filter_map(|value| definition(function, *value))
        .collect();
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        let opcode = function.dfg.insts[inst].opcode();
        if opcode.can_store() {
            return None;
        }
        if !opcode.can_load() {
            continue;
        }
        if function.dfg.insts[inst].memflags_data(&function.dfg)
            != Some(cranelift_codegen::ir::MemFlagsData::new())
        {
            return None;
        }
        let block = function.layout.inst_block(inst)?;
        if (header_loads.contains(&inst) && block == headers)
            || (argument_loads.contains(&inst) && block == body)
        {
            continue;
        }
        return None;
    }
    Some(())
}

pub(crate) fn verify_entry(
    function: &Function,
    identity: NativeFunctionIdentity,
) -> Option<VerifiedIntegerMachineChildClif> {
    if identity.role() != NativeFunctionRole::ExecutionWordIntegerEntry
        || !function.global_values.is_empty()
        || function.stack_limit.is_some()
        || !function.sized_stack_slots.is_empty()
        || !function.dynamic_stack_slots.is_empty()
    {
        return None;
    }
    verify_effect_inventory(function)?;
    let entry = function.layout.blocks().next()?;
    let params = function.dfg.block_params(entry);
    let mut calls = inventory(function);
    let (call, Opcode::Call) = calls.next()? else {
        return None;
    };
    if calls.next().is_some() || params.len() != 3 {
        return None;
    }
    let InstructionData::Call { func_ref, .. } = function.dfg.insts[call] else {
        return None;
    };
    let signature = &function.dfg.signatures[function.dfg.ext_funcs[func_ref].signature];
    if signature.params != [AbiParam::new(I64); 13]
        || signature.returns != [AbiParam::new(I32)]
        || signature.call_conv != CallConv::SystemV
        || function.signature.params != [AbiParam::new(I64); 3]
        || function.signature.returns != [AbiParam::new(I32)]
        || function.signature.call_conv != CallConv::SystemV
    {
        return None;
    }
    let result = *function.dfg.inst_results(call).first()?;
    let returned = function.layout.next_inst(call)?;
    if function.dfg.insts[returned].opcode() != Opcode::Return
        || function.dfg.inst_args(returned) != [result]
    {
        return None;
    }
    let mut refusal = None;
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        if function.dfg.insts[inst].opcode() == Opcode::Return && inst != returned {
            if function.layout.inst_block(inst).is_none()
                || function.dfg.inst_args(inst).len() != 1
                || constant(function, function.dfg.inst_args(inst)[0]) != Some(4)
            {
                return None;
            }
            if refusal.replace(function.layout.inst_block(inst)?).is_some() {
                return None;
            }
        }
    }
    let refusal = refusal?;
    let args = function.dfg.inst_args(call);
    if args.len() != 13
        || !same(function, args[10], params[0])
        || !same(function, args[11], params[1])
        || !same(function, args[12], params[2])
    {
        return None;
    }
    for (index, offset) in [
        offset_of!(FramePrefix, x),
        offset_of!(FramePrefix, y),
        offset_of!(FramePrefix, parents),
        offset_of!(FramePrefix, parent_capacity),
        offset_of!(FramePrefix, metadata),
        offset_of!(FramePrefix, reductions),
        offset_of!(FramePrefix, observed_interrupt),
    ]
    .into_iter()
    .enumerate()
    {
        if !same(function, loaded(function, args[index], offset)?, params[2]) {
            return None;
        }
    }
    if !same(
        function,
        loaded(function, args[7], offset_of!(RuntimePrefix, interrupt))?,
        params[0],
    ) || !same(
        function,
        loaded(function, args[8], offset_of!(FramePrefix, resume))?,
        params[2],
    ) || !same(
        function,
        loaded(function, args[9], offset_of!(FramePrefix, parent_count))?,
        params[2],
    ) {
        return None;
    }
    verify_entry_memory(function, params, call, refusal)?;
    Some(VerifiedIntegerMachineChildClif {
        identity,
        stencil: stencil_digest(function),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::cursor::{Cursor, FuncCursor};
    use cranelift_codegen::ir::types::I8;
    use cranelift_codegen::ir::{InstBuilder, MemFlagsData};

    fn draft(fixture: &str, head: &str) -> (IntegerBodyDraft, NativeFunctionIdentity) {
        let bifs = BifTable::new();
        let beam =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture)).unwrap();
        let module = dreamvm_ir::lower(&beam, &bifs).unwrap();
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == head)
            })
            .unwrap();
        let identity =
            NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ExecutionWordIntegerBody);
        let draft =
            lower_execution_word_integer_body(&module, head, &bifs, CallConv::SystemV).unwrap();
        (draft, identity)
    }

    fn scalar_binary_draft() -> (DreamModule, IntegerBodyDraft) {
        let bifs = BifTable::new();
        let beam = dreamvm_loader::parse_beam(include_bytes!(
            "../../../dreamvm-test-fixtures/fixtures/subsys_binparse.beam"
        ))
        .unwrap();
        let module = dreamvm_ir::lower(&beam, &bifs).unwrap();
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "walk")
            })
            .unwrap();
        let draft =
            lower_execution_word_integer_body(&module, head, &bifs, CallConv::SystemV).unwrap();
        assert!(
            !draft.scalar_binary.is_empty(),
            "fixture must reach an admitted helper site"
        );
        (module, draft)
    }

    fn scalar_binary_identity(module: &DreamModule) -> NativeFunctionIdentity {
        let head = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "walk")
            })
            .unwrap();
        NativeFunctionIdentity::new(head.entry.0, NativeFunctionRole::ExecutionWordIntegerBody)
    }

    #[test]
    fn scalar_binary_calls_enter_the_complete_body_inventory() {
        let (module, draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        assert!(verify_body(&draft, identity).is_none());
        assert!(verify_body_with_module(&draft, identity, &module).is_some());
        let actual_calls: BTreeSet<_> = inventory(&draft.context.func)
            .map(|(inst, _)| inst)
            .collect();
        assert_eq!(
            scalar_binary_calls(&draft, &module).unwrap().calls,
            actual_calls
        );
    }

    #[test]
    fn scalar_binary_full_proof_rejects_unreachable_foreign_calls() {
        let (module, mut draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        assert!(verify_body_with_module(&draft, identity, &module).is_some());
        let function = &mut draft.context.func;
        let block = function.dfg.make_block();
        function.layout.append_block(block);
        let call = draft.scalar_binary[0].call;
        let InstructionData::CallIndirect { sig_ref, .. } = function.dfg.insts[call] else {
            unreachable!()
        };
        {
            let mut cursor = FuncCursor::new(function).at_bottom(block);
            let pointer = cursor.ins().iconst(I64, 1);
            let values = [cursor.ins().iconst(I64, 0); 4];
            cursor.ins().call_indirect(sig_ref, pointer, &values);
            let status = cursor.ins().iconst(I32, 5);
            cursor.ins().return_(&[status]);
        }
        assert!(verify_body_with_module(&draft, identity, &module).is_none());

        let (module, mut draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        let call = draft.scalar_binary[0].call;
        draft.context.func.layout.remove_inst(call);
        assert!(verify_body_with_module(&draft, identity, &module).is_none());
    }

    #[test]
    fn scalar_binary_full_proof_rejects_source_and_success_alias_mutations() {
        let (mut module, draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        let source = draft.scalar_binary[0].row.source();
        module.instructions[source.offset.index()] = dreamvm_ir::Instruction::Return;
        assert!(verify_body_with_module(&draft, identity, &module).is_none());

        let (module, mut draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        let emission = draft
            .scalar_binary
            .iter()
            .find(|emission| !emission.results.is_empty())
            .unwrap();
        let result = emission.results[0].2;
        let destination = emission.results[0].0;
        let original = emission.source_x[usize::from(emission.row.source_x())];
        let jump = emission.success_jump;
        let args = draft.context.func.dfg.inst_args_mut(jump);
        if let Some(transmitted) = args.iter_mut().find(|arg| **arg == result) {
            *transmitted = original;
        } else {
            draft
                .scalar_binary
                .iter_mut()
                .find(|site| site.success_jump == jump)
                .unwrap()
                .successor_x
                .as_mut()
                .unwrap()[match destination {
                Register::X(index) => usize::from(index),
                _ => unreachable!(),
            }] = original;
        }
        assert!(verify_body_with_module(&draft, identity, &module).is_none());
    }

    #[test]
    fn scalar_binary_call_and_receipt_cannot_swap_the_source_register() {
        let (module, mut draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        assert!(verify_body_with_module(&draft, identity, &module).is_some());
        let emission = &draft.scalar_binary[0];
        let source = usize::from(emission.row.source_x());
        let wrong = emission
            .source_x
            .iter()
            .enumerate()
            .find(|(index, value)| {
                *index != source && !same(&draft.context.func, **value, emission.source_x[source])
            })
            .map(|(_, value)| *value)
            .expect("field walk has distinct X values");
        let call = emission.call;
        draft.scalar_binary[0].source_x[source] = wrong;
        draft.scalar_binary[0].input = wrong;
        draft.context.func.dfg.inst_args_mut(call)[3] = wrong;
        assert!(scalar_binary_calls(&draft, &module).is_none());
        assert!(verify_body_with_module(&draft, identity, &module).is_none());
    }

    #[test]
    fn scalar_binary_full_proof_rejects_exit_bank_and_guard_bypass() {
        let (module, mut draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        let exit = draft
            .exits
            .iter()
            .find(|exit| exit.block == draft.scalar_binary[0].incident)
            .unwrap();
        let store = exit
            .term_stores
            .iter()
            .find_map(|(location, store, _)| {
                matches!(
                    location.location,
                    dreamvm_native_statepoint::StatepointLocation::RunningXBank { .. }
                )
                .then_some(*store)
            })
            .unwrap();
        let wrong = FuncCursor::new(&mut draft.context.func)
            .at_inst(store)
            .ins()
            .iconst(I64, 0x1234);
        draft.context.func.dfg.inst_args_mut(store)[0] = wrong;
        assert!(verify_body_with_module(&draft, identity, &module).is_none());

        let (module, mut draft) = scalar_binary_draft();
        let identity = scalar_binary_identity(&module);
        let emission = &draft.scalar_binary[0];
        let accepted = draft.context.func.layout.inst_block(emission.call).unwrap();
        let edge = cranelift_codegen::ir::BlockCall::new(
            accepted,
            [],
            &mut draft.context.func.dfg.value_lists,
        );
        let InstructionData::Brif { blocks, .. } =
            &mut draft.context.func.dfg.insts[emission.target_guard]
        else {
            unreachable!()
        };
        blocks[0] = edge;
        assert!(verify_body_with_module(&draft, identity, &module).is_none());
    }

    #[test]
    fn scalar_binary_source_poll_keeps_its_interrupt_and_budget_guards() {
        for mutation in 0..5 {
            let bifs = BifTable::new();
            let beam = dreamvm_loader::parse_beam(include_bytes!(
                "../../../dreamvm-test-fixtures/fixtures/subsys_binparse.beam"
            ))
            .unwrap();
            let mut module = dreamvm_ir::lower(&beam, &bifs).unwrap();
            let head = module
                .functions
                .iter()
                .find(|function| {
                    module
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "walk")
                })
                .unwrap()
                .clone();
            // Exercise the distinct start -> polled-match lowering shape by
            // recording a label offset at `bs_match` so `bs_start_match3` and
            // `bs_match` stay adjacent (`external_successors` polled) without
            // fusing into a single `StartAndMatch` site.
            let (start_ip, end_ip) = crate::compiler::function_instruction_range(&module, &head);
            let bs_match_ip = (start_ip..end_ip)
                .find(|&ip| {
                    matches!(
                        module.instructions[ip],
                        dreamvm_ir::Instruction::BsMatch { .. }
                    )
                })
                .expect("walk/2 has bs_match");
            module
                .label_offsets
                .insert(dreamvm_ir::Label(9999), bs_match_ip);
            let mut draft =
                lower_execution_word_integer_body(&module, &head, &bifs, CallConv::SystemV)
                    .unwrap();
            let identity = scalar_binary_identity(&module);
            assert!(verify_body_with_module(&draft, identity, &module).is_some());
            let emission = draft
                .scalar_binary
                .iter()
                .find(|emission| {
                    let source = draft.source_blocks[&emission.row.source().offset.index()];
                    draft.context.func.layout.inst_block(emission.target_load) != Some(source)
                })
                .expect("field walk polls before a match");
            let source = draft.source_blocks[&emission.row.source().offset.index()];
            let first = draft.context.func.layout.last_inst(source).unwrap();
            let InstructionData::Brif { blocks, .. } = draft.context.func.dfg.insts[first] else {
                unreachable!()
            };
            let after_interrupt = blocks[1].block(&draft.context.func.dfg.value_lists);
            let second = draft
                .context
                .func
                .layout
                .last_inst(after_interrupt)
                .unwrap();
            match mutation {
                0 | 1 => {
                    let branch = if mutation == 0 { first } else { second };
                    let InstructionData::Brif { arg, .. } = draft.context.func.dfg.insts[branch]
                    else {
                        unreachable!()
                    };
                    let compare = definition(&draft.context.func, arg).unwrap();
                    let InstructionData::IntCompare { cond, .. } =
                        &mut draft.context.func.dfg.insts[compare]
                    else {
                        unreachable!()
                    };
                    *cond = if mutation == 0 {
                        IntCC::Equal
                    } else {
                        IntCC::UnsignedLessThanOrEqual
                    };
                }
                2 => {
                    let InstructionData::Brif { arg, .. } = draft.context.func.dfg.insts[second]
                    else {
                        unreachable!()
                    };
                    let mut cursor = FuncCursor::new(&mut draft.context.func).at_inst(second);
                    let never = cursor.ins().iconst(I8, 0);
                    let masked = cursor.ins().band(arg, never);
                    draft.context.func.dfg.inst_args_mut(second)[0] = masked;
                }
                3 => {
                    let emission_block = draft
                        .context
                        .func
                        .layout
                        .inst_block(emission.target_load)
                        .unwrap();
                    let bypass = cranelift_codegen::ir::BlockCall::new(
                        emission_block,
                        [],
                        &mut draft.context.func.dfg.value_lists,
                    );
                    let InstructionData::Brif { blocks, .. } =
                        &mut draft.context.func.dfg.insts[first]
                    else {
                        unreachable!()
                    };
                    blocks[1] = bypass;
                }
                _ => {
                    let emission_block = draft
                        .context
                        .func
                        .layout
                        .inst_block(emission.target_load)
                        .unwrap();
                    draft
                        .source_blocks
                        .insert(emission.row.source().offset.index(), emission_block);
                }
            }
            assert!(verify_body_with_module(&draft, identity, &module).is_none());
        }
    }

    #[test]
    fn scalar_binary_shape_rejects_target_and_scratch_mutations() {
        let (module, draft) = scalar_binary_draft();
        assert!(
            verify_body_with_module(&draft, scalar_binary_identity(&module), &module).is_some()
        );
        for field in 0..4 {
            let (module, mut draft) = scalar_binary_draft();
            let emission = &draft.scalar_binary[0];
            let inst = [
                emission.target_load,
                emission.callback_load,
                emission.context_load,
                emission.scratch_load,
            ][field];
            let InstructionData::Load { offset, .. } = &mut draft.context.func.dfg.insts[inst]
            else {
                panic!("recorded target field is an actual load");
            };
            *offset = (i32::from(*offset) + 8).into();
            assert!(
                verify_body_with_module(&draft, scalar_binary_identity(&module), &module).is_none(),
                "field {field}"
            );
        }
    }

    #[test]
    fn scalar_binary_shape_rejects_result_load_mutation() {
        let (module, mut draft) = scalar_binary_draft();
        let load = draft
            .scalar_binary
            .iter()
            .find_map(|emission| emission.results.first().map(|(_, inst, _)| *inst))
            .expect("fixture extracts a scalar field");
        let InstructionData::Load { offset, .. } = &mut draft.context.func.dfg.insts[load] else {
            panic!("result is loaded from scratch");
        };
        *offset = (i32::from(*offset) + 8).into();
        assert!(
            verify_body_with_module(&draft, scalar_binary_identity(&module), &module).is_none()
        );
    }

    #[test]
    fn scalar_binary_shape_rejects_signature_and_status_mutations() {
        let (module, mut draft) = scalar_binary_draft();
        let call = draft.scalar_binary[0].call;
        let InstructionData::CallIndirect { sig_ref, .. } = draft.context.func.dfg.insts[call]
        else {
            panic!("recorded callback is indirect");
        };
        draft.context.func.dfg.signatures[sig_ref].returns.clear();
        assert!(
            verify_body_with_module(&draft, scalar_binary_identity(&module), &module).is_none()
        );

        for index in 0..3 {
            let (module, mut draft) = scalar_binary_draft();
            let branch = draft.scalar_binary[0].status_branches[index];
            let InstructionData::Brif { arg, .. } = draft.context.func.dfg.insts[branch] else {
                panic!("status dispatch is conditional");
            };
            let compare = definition(&draft.context.func, arg).unwrap();
            let InstructionData::IntCompare { cond, .. } =
                &mut draft.context.func.dfg.insts[compare]
            else {
                panic!("status branch tests the callback result");
            };
            *cond = IntCC::NotEqual;
            assert!(
                verify_body_with_module(&draft, scalar_binary_identity(&module), &module).is_none(),
                "status {index}"
            );
        }
        for index in 0..3 {
            let (module, mut draft) = scalar_binary_draft();
            let branch = draft.scalar_binary[0].status_branches[index];
            let InstructionData::Brif { arg, .. } = draft.context.func.dfg.insts[branch] else {
                unreachable!()
            };
            let mut cursor = FuncCursor::new(&mut draft.context.func).at_inst(branch);
            let never = cursor.ins().iconst(I8, 0);
            let masked = cursor.ins().band(arg, never);
            draft.context.func.dfg.inst_args_mut(branch)[0] = masked;
            assert!(
                verify_body_with_module(&draft, scalar_binary_identity(&module), &module).is_none(),
                "suppressed status {index}"
            );
        }
    }

    fn machine_call(function: &Function) -> Inst {
        inventory(function)
            .find(|(_, opcode)| *opcode == Opcode::CallIndirect)
            .unwrap()
            .0
    }
    #[test]
    fn forwarding_guards_are_actual_completed_comparisons() {
        let (original, identity) = draft("callext_bif_loop", "run");
        assert_eq!(original.forwardings.len(), 1);
        assert!(verify_body(&original, identity).is_some());
        let checks = original.forwardings[0].checks.len();
        for index in 0..checks + 3 {
            let (mut draft, identity) = draft("callext_bif_loop", "run");
            let forwarding = &draft.forwardings[0];
            let function = &mut draft.context.func;
            if index < checks {
                let compare = definition(function, forwarding.checks[index]).unwrap();
                let InstructionData::IntCompare { cond, .. } = &mut function.dfg.insts[compare]
                else {
                    panic!("forwarding check is an actual comparison");
                };
                *cond = if *cond == IntCC::Equal {
                    IntCC::NotEqual
                } else {
                    IntCC::Equal
                };
            } else {
                let branch = [
                    forwarding.target_guard,
                    forwarding.active_guard,
                    forwarding.observer_guard,
                ][index - checks];
                let always = FuncCursor::new(function)
                    .at_inst(branch)
                    .ins()
                    .iconst(I8, 1);
                function.dfg.inst_args_mut(branch)[0] = always;
            }
            assert!(verify_body(&draft, identity).is_none(), "guard {index}");
        }
    }
    #[test]
    fn forwarding_memory_is_exact_and_guarded_before_each_read() {
        let (original, _) = draft("callext_bif_loop", "run");
        let fields = original.forwardings[0].field_loads.len();
        for index in 0..fields + 7 {
            let (mut draft, identity) = draft("callext_bif_loop", "run");
            let forwarding = &draft.forwardings[0];
            let function = &mut draft.context.func;
            if index <= fields {
                let inst = if index == fields {
                    forwarding.target_load
                } else {
                    forwarding.field_loads[index].1
                };
                let InstructionData::Load { offset, .. } = &mut function.dfg.insts[inst] else {
                    panic!("forwarding record field is a load");
                };
                *offset = (i32::from(*offset) + 8).into();
            } else {
                let atomics = [
                    forwarding.trace_load,
                    forwarding.debugger_load,
                    forwarding.epoch_load,
                ];
                let atomic = atomics[(index - fields - 1) % 3];
                if index <= fields + 3 {
                    function.dfg.inst_args_mut(atomic)[0] = forwarding.target;
                } else {
                    // Even an unchanged address cannot be read before the
                    // original null/active/observer admission chain.
                    function.layout.remove_inst(atomic);
                    function.layout.insert_inst(atomic, forwarding.target_load);
                }
            }
            assert!(verify_body(&draft, identity).is_none(), "load {index}");
        }
    }
    #[test]
    fn forwarding_cannot_change_the_debit_operand_result_or_successor() {
        for mutation in 0..8 {
            let (mut draft, identity) = draft("callext_bif_loop", "run");
            let forwarding = &draft.forwardings[0];
            let function = &mut draft.context.func;
            let selected = definition(function, forwarding.selected).unwrap();
            let jump = function.layout.last_inst(forwarding.accepted).unwrap();
            match mutation {
                0 => {
                    // Selecting a token's cached word is not permission to
                    // substitute it for the current tagged SSA operand.
                    let cached = function.dfg.inst_results(forwarding.field_loads[3].1)[0];
                    function.dfg.inst_args_mut(selected)[1] = cached;
                }
                1 => {
                    let choose = definition(function, function.dfg.inst_args(selected)[0]).unwrap();
                    let one = FuncCursor::new(function)
                        .at_inst(choose)
                        .ins()
                        .iconst(I64, 1);
                    function.dfg.inst_args_mut(choose)[1] = one;
                }
                2 => {
                    function.dfg.inst_args_mut(forwarding.debit)[1] = forwarding.arguments[0];
                }
                3 => {
                    let current = function.dfg.inst_args(forwarding.debit)[0];
                    let extra = FuncCursor::new(function)
                        .at_inst(forwarding.debit)
                        .ins()
                        .isub(current, forwarding.debit_value);
                    function.dfg.inst_args_mut(forwarding.debit)[0] = extra;
                }
                4 => {
                    // A detached subtraction cannot remain a debit witness.
                    function.layout.remove_inst(forwarding.debit);
                }
                5 => {
                    let dfg = &mut function.dfg;
                    let InstructionData::Jump { destination, .. } = &mut dfg.insts[jump] else {
                        panic!("forwarding continues by a jump");
                    };
                    destination.set_block(forwarding.fallback, &mut dfg.value_lists);
                }
                6 | 7 => {
                    let x_index = if mutation == 6 { 0 } else { 1 };
                    let value = function
                        .dfg
                        .resolve_aliases(forwarding.successor_x[x_index]);
                    match function.dfg.value_def(value) {
                        ValueDef::Param(block, index) => {
                            assert_eq!(block, forwarding.successor_block);
                            let dfg = &mut function.dfg;
                            let InstructionData::Jump { destination, .. } = &mut dfg.insts[jump]
                            else {
                                panic!("forwarding continues by a jump");
                            };
                            let mut ordinal = 0;
                            destination.update_args(&mut dfg.value_lists, |arg| {
                                let arg = if ordinal == index {
                                    forwarding.arguments[0].into()
                                } else {
                                    arg
                                };
                                ordinal += 1;
                                arg
                            });
                        }
                        ValueDef::Result(inst, _)
                            if x_index == 1
                                && constant(function, value)
                                    == Some(dreamvm_term::fixnum::NIL_WORD) =>
                        {
                            let InstructionData::UnaryImm {
                                opcode: Opcode::Iconst,
                                imm,
                            } = &mut function.dfg.insts[inst]
                            else {
                                panic!("canonical nil is emitted as an integer constant");
                            };
                            *imm = 1.into();
                        }
                        _ if x_index == 0 => {
                            panic!("forwarding successor joins its result with canonical reload")
                        }
                        _ => panic!("the successor's invalidated X1 is canonical nil"),
                    }
                }
                _ => unreachable!("the mutation range is exhaustive"),
            }
            assert!(
                verify_body(&draft, identity).is_none(),
                "forwarding mutation {mutation}"
            );
        }
    }

    fn insert_effect(function: &mut Function, anchor: Inst, mutation: usize, detached: bool) {
        let entry = function.layout.blocks().next().unwrap();
        let condition = function.dfg.block_params(entry)[0];
        let mut cursor = FuncCursor::new(function).at_inst(anchor);
        let effect = match mutation {
            0 => cursor
                .ins()
                .trapz(condition, cranelift_codegen::ir::TrapCode::INTEGER_OVERFLOW),
            1 => cursor
                .ins()
                .trapnz(condition, cranelift_codegen::ir::TrapCode::INTEGER_OVERFLOW),
            _ => cursor.ins().fence(),
        };
        if detached {
            function.layout.remove_inst(effect);
        }
    }

    #[test]
    fn non_call_effects_refuse_in_closed_and_linked_bodies() {
        for (fixture, head) in [("fib", "fib"), ("jit_callext_a", "run")] {
            for mutation in 0..3 {
                for detached in [false, true] {
                    let (mut draft, identity) = draft(fixture, head);
                    assert!(verify_body(&draft, identity).is_some());
                    let anchor = draft
                        .context
                        .func
                        .layout
                        .last_inst(draft.refusal.block)
                        .unwrap();
                    insert_effect(&mut draft.context.func, anchor, mutation, detached);
                    assert!(
                        verify_body(&draft, identity).is_none(),
                        "{fixture}, effect {mutation}, detached {detached}"
                    );
                }
            }
        }
    }

    #[test]
    fn canonical_branches_must_remain_attached() {
        for (fixture, head) in [("fib", "fib"), ("jit_callext_a", "run")] {
            for opcode in [Opcode::Jump, Opcode::Brif] {
                let (mut draft, identity) = draft(fixture, head);
                assert!(verify_body(&draft, identity).is_some());
                let function = &mut draft.context.func;
                let branch = function
                    .layout
                    .blocks()
                    .flat_map(|block| function.layout.block_insts(block))
                    .find(|inst| function.dfg.insts[*inst].opcode() == opcode)
                    .unwrap();
                function.layout.remove_inst(branch);
                assert!(
                    verify_body(&draft, identity).is_none(),
                    "{fixture}, {opcode}"
                );
            }
        }
    }

    #[test]
    fn canonical_stores_need_exact_publication_membership() {
        for (fixture, head) in [("fib", "fib"), ("jit_callext_a", "run")] {
            for refusal in [false, true] {
                let (mut draft, identity) = draft(fixture, head);
                assert!(verify_body(&draft, identity).is_some());
                let block =
                    if refusal {
                        draft.refusal.block
                    } else {
                        draft
                            .exits
                            .iter()
                            .find(|exit| {
                                draft.execution.iter().flat_map(|ir| ir.instructions()).any(
                                    |node| {
                                        node.source == exit.source
                                            && node.actions().iter().any(|action| {
                                                matches!(
                                                    action.kind,
                                                    ControlFlowEdgeKind::CallReturn {
                                                        target: CallTarget::External { .. }
                                                    }
                                                )
                                            })
                                    },
                                )
                            })
                            .unwrap_or(&draft.exits[0])
                            .block
                    };
                let function = &mut draft.context.func;
                let parent_x = function
                    .dfg
                    .block_params(function.layout.blocks().next().unwrap())[0];
                let anchor = function.layout.last_inst(block).unwrap();
                let mut cursor = FuncCursor::new(function).at_inst(anchor);
                let nil = cursor
                    .ins()
                    .iconst(I64, dreamvm_term::fixnum::NIL_WORD as i64);
                cursor.ins().store(MemFlagsData::new(), nil, parent_x, 0);
                assert!(
                    verify_body(&draft, identity).is_none(),
                    "{fixture}, refusal {refusal}"
                );
            }
        }
        let (mut draft, identity) = draft("fib", "fib");
        let exit = draft
            .exits
            .iter_mut()
            .find(|exit| !exit.normalization_stores.is_empty())
            .unwrap();
        exit.normalization_stores.pop();
        assert!(
            verify_body(&draft, identity).is_none(),
            "normalization inventory is complete"
        );
    }

    #[test]
    fn scalar_refusal_stores_are_independently_qualified() {
        for mutation in 0..4 {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let inst = draft.refusal.scalar_stores[1].1;
            match mutation {
                0 => draft.refusal.scalar_stores[1].0 = 0,
                1 => draft.refusal.scalar_stores[1].1 = draft.refusal.scalar_stores[0].1,
                2 => {
                    let InstructionData::Store { offset, .. } =
                        &mut draft.context.func.dfg.insts[inst]
                    else {
                        unreachable!()
                    };
                    *offset = 0.into();
                }
                _ => {
                    let function = &mut draft.context.func;
                    let reductions = function
                        .dfg
                        .block_params(function.layout.blocks().next().unwrap())[5];
                    function.dfg.inst_args_mut(inst)[0] = reductions;
                }
            }
            assert!(
                verify_body(&draft, identity).is_none(),
                "refusal mutation {mutation}"
            );
        }
    }

    #[test]
    fn defensive_refusal_cannot_restore_entry_scalars_or_forge_current_state() {
        for slot in 0..2 {
            for forge_witness in [false, true] {
                let (mut draft, identity) = draft("fib", "fib");
                assert!(verify_body(&draft, identity).is_some());
                let function = &draft.context.func;
                let entry = function.layout.blocks().next().unwrap();
                let initial = function.dfg.block_params(entry)[if slot == 0 { 5 } else { 9 }];
                let field = if slot == 0 { 0 } else { 3 };
                let ordinary = draft.refusal.scalar_stores[field].1;
                let defensive = draft.defensive_refusal.scalar_stores[field].1;
                let current = draft.scalar_entries[&draft.defensive_refusal.block][slot];
                assert!(same(function, function.dfg.inst_args(ordinary)[0], initial));
                assert!(same(
                    function,
                    function.dfg.inst_args(defensive)[0],
                    current
                ));
                assert!(
                    !same(function, current, initial),
                    "real body work changes the scalar"
                );
                draft.context.func.dfg.inst_args_mut(defensive)[0] = initial;
                if forge_witness {
                    draft
                        .scalar_entries
                        .get_mut(&draft.defensive_refusal.block)
                        .unwrap()[slot] = initial;
                }
                cranelift_codegen::verify_function(
                    &draft.context.func,
                    &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
                )
                .expect("stale defensive scalar retains valid CLIF");
                assert!(
                    verify_body(&draft, identity).is_none(),
                    "slot {slot}, forged witness {forge_witness}"
                );
            }
        }
    }

    #[test]
    fn ordinary_publication_cannot_replay_initial_budget_or_parent_count() {
        for slot in [0, 1] {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let function = &draft.context.func;
            let initial = function
                .dfg
                .block_params(function.layout.blocks().next().unwrap())
                [if slot == 0 { 5 } else { 9 }];
            let offset = if slot == 0 { 0 } else { 24 };
            let inst = draft
                .exits
                .iter()
                .filter(|exit| slot != 0 || exit.exit as u32 == 0)
                .flat_map(|exit| exit.scalar_stores)
                .find_map(|(actual, inst)| {
                    (actual == offset && !same(function, function.dfg.inst_args(inst)[0], initial))
                        .then_some(inst)
                })
                .expect("real recursion changes the published scalar");
            draft.context.func.dfg.inst_args_mut(inst)[0] = initial;
            assert!(
                verify_body(&draft, identity).is_none(),
                "scalar slot {slot}"
            );
        }
    }

    #[test]
    fn block_entry_witness_and_phi_edges_cannot_reset_paid_budget() {
        for change_witness in [false, true] {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let function = &draft.context.func;
            let initial = function
                .dfg
                .block_params(function.layout.blocks().next().unwrap())[5];
            if change_witness {
                let exit = draft
                    .exits
                    .iter()
                    .find(|exit| exit.exit as u32 == 0)
                    .unwrap();
                let store = exit
                    .scalar_stores
                    .iter()
                    .find(|(offset, _)| *offset == 0)
                    .unwrap()
                    .1;
                draft.scalar_entries.get_mut(&exit.block).unwrap()[0] = initial;
                draft.context.func.dfg.inst_args_mut(store)[0] = initial;
            } else {
                let cfg = ControlFlowGraph::with_function(function);
                let (block, index, predecessor) = draft
                    .scalar_entries
                    .iter()
                    .find_map(|(block, values)| {
                        match function
                            .dfg
                            .value_def(function.dfg.resolve_aliases(values[0]))
                        {
                            ValueDef::Param(owner, index)
                                if owner == *block && !same(function, values[0], initial) =>
                            {
                                cfg.pred_iter(*block)
                                    .find(|pred| {
                                        function.dfg.insts[pred.inst]
                                            .branch_destination(
                                                &function.dfg.jump_tables,
                                                &function.dfg.exception_tables,
                                            )
                                            .iter()
                                            .any(|edge| {
                                                edge.block(&function.dfg.value_lists) == *block
                                                    && edge
                                                        .args(&function.dfg.value_lists)
                                                        .nth(index)
                                                        .and_then(|arg| arg.as_value())
                                                        .is_some_and(|value| {
                                                            !same(function, value, initial)
                                                        })
                                            })
                                    })
                                    .map(|pred| (*block, index, pred.inst))
                            }
                            _ => None,
                        }
                    })
                    .expect("real recursion has a budget phi with a paid predecessor");
                let function = &mut draft.context.func;
                let dfg = &mut function.dfg;
                let edges = dfg.insts[predecessor]
                    .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables);
                let edge = edges
                    .iter_mut()
                    .find(|edge| edge.block(&dfg.value_lists) == block)
                    .unwrap();
                let mut ordinal = 0;
                edge.update_args(&mut dfg.value_lists, |arg| {
                    let result = if ordinal == index {
                        initial.into()
                    } else {
                        arg
                    };
                    ordinal += 1;
                    result
                });
            }
            assert!(
                verify_body(&draft, identity).is_none(),
                "witness mutation {change_witness}"
            );
        }
    }

    #[test]
    fn scalar_leaf_accepts_words_and_deopts_before_unpacking() {
        let (draft, identity) = draft("jit_callext_b", "add");
        assert!(verify_body(&draft, identity).is_some());
        let function = &draft.context.func;
        let cfg = ControlFlowGraph::with_function(function);
        for predecessor in cfg.pred_iter(draft.refusal.block) {
            if let InstructionData::Brif { arg, .. } = function.dfg.insts[predecessor.inst] {
                let compare = definition(function, arg).unwrap();
                if let InstructionData::IntCompare { args, .. } = function.dfg.insts[compare] {
                    assert!(
                        !definition(function, args[0])
                            .is_some_and(|inst| function.dfg.insts[inst].opcode() == Opcode::Band)
                    );
                }
            }
        }
        assert!(
            draft
                .exits
                .iter()
                .filter(|exit| exit.exit as u32 == 3)
                .any(|exit| {
                    cfg.pred_iter(exit.block).any(|predecessor| {
                        let InstructionData::Brif { arg, blocks, .. } =
                            function.dfg.insts[predecessor.inst]
                        else {
                            return false;
                        };
                        let Some(compare) = definition(function, arg) else {
                            return false;
                        };
                        let InstructionData::IntCompare { args, .. } = function.dfg.insts[compare]
                        else {
                            return false;
                        };
                        blocks[1].block(&function.dfg.value_lists) == exit.block
                            && constant(function, args[1]) == Some(dreamvm_term::fixnum::SMALL_TAG)
                            && definition(function, args[0]).is_some_and(|inst| {
                                function.dfg.insts[inst].opcode() == Opcode::Band
                            })
                    })
                }),
            "non-Small bank words have an original-source Deopt"
        );
    }

    #[test]
    fn pure_scalar_groups_unpack_only_canonical_input_and_parent_loads() {
        for (fixture, head) in [("fib", "fib"), ("jit_callext_b", "add")] {
            let (draft, identity) = draft(fixture, head);
            assert!(verify_body(&draft, identity).is_some());
            assert!(!draft.canonical_inputs.is_empty());
            let function = &draft.context.func;
            let entry_source = draft
                .execution
                .iter()
                .find(|ir| ir.source.entry.0 == identity.entry_label())
                .unwrap()
                .instructions()
                .first()
                .unwrap()
                .source;
            assert!(
                draft
                    .canonical_inputs
                    .iter()
                    .any(|input| input.source == entry_source)
            );
            for block in function.layout.blocks() {
                for inst in function.layout.block_insts(block) {
                    if let InstructionData::Binary {
                        opcode: Opcode::Band,
                        args,
                    } = function.dfg.insts[inst]
                        && constant(function, args[1]) == Some(dreamvm_term::fixnum::TAG_MASK)
                    {
                        assert_eq!(
                            function.dfg.insts[definition(function, args[0]).unwrap()].opcode(),
                            Opcode::Load,
                            "payload arithmetic adds no repeated tagged-operand checks"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn canonical_bank_deopt_needs_exact_copy_guard_and_frontier() {
        use cranelift_codegen::ir::BlockCall;
        for mutation in 0..6 {
            let (mut draft, identity) = draft("jit_callext_b", "add");
            assert!(verify_body(&draft, identity).is_some());
            let input = &draft.canonical_inputs[0];
            let load = input.loads[0];
            let deopt = input.deopt;
            match mutation {
                0 => {
                    let exit = draft.exits.iter().find(|exit| exit.block == deopt).unwrap();
                    let word = exit.term_stores[0].2;
                    let load = definition(&draft.context.func, word).unwrap();
                    let InstructionData::Load { offset, .. } =
                        &mut draft.context.func.dfg.insts[load]
                    else {
                        unreachable!()
                    };
                    *offset = 8.into();
                }
                1 => {
                    let InstructionData::Load { offset, .. } =
                        &mut draft.context.func.dfg.insts[load]
                    else {
                        unreachable!()
                    };
                    *offset = 8.into();
                }
                2 => {
                    draft.canonical_inputs.remove(0);
                }
                3 => {
                    let function = &mut draft.context.func;
                    let block = function.layout.inst_block(load).unwrap();
                    let guard = function.layout.last_inst(block).unwrap();
                    let InstructionData::Brif { blocks, .. } = function.dfg.insts[guard] else {
                        unreachable!()
                    };
                    let arguments: Vec<_> = blocks[1].args(&function.dfg.value_lists).collect();
                    let relay = function.dfg.make_block();
                    function.layout.append_block(relay);
                    FuncCursor::new(function)
                        .at_bottom(relay)
                        .ins()
                        .jump(deopt, &arguments);
                    draft
                        .scalar_entries
                        .insert(relay, draft.scalar_entries[&block]);
                    let edge = BlockCall::new(relay, [], &mut function.dfg.value_lists);
                    let InstructionData::Brif { blocks, .. } = &mut function.dfg.insts[guard]
                    else {
                        unreachable!()
                    };
                    blocks[1] = edge;
                    cranelift_codegen::verify_function(
                        function,
                        &cranelift_codegen::settings::Flags::new(
                            cranelift_codegen::settings::builder(),
                        ),
                    )
                    .expect("canonical-input relay retains valid CLIF");
                }
                4 => {
                    let function = &mut draft.context.func;
                    let mut block = function.layout.inst_block(load).unwrap();
                    while let InstructionData::Brif { blocks, .. } =
                        function.dfg.insts[function.layout.last_inst(block).unwrap()]
                    {
                        block = blocks[0].block(&function.dfg.value_lists);
                    }
                    let jump = function.layout.last_inst(block).unwrap();
                    let fresh = function.layout.inst_block(load).unwrap();
                    assert!(function.dfg.block_params(fresh).is_empty());
                    let edge = BlockCall::new(fresh, [], &mut function.dfg.value_lists);
                    let InstructionData::Jump { destination, .. } = &mut function.dfg.insts[jump]
                    else {
                        unreachable!()
                    };
                    *destination = edge;
                    cranelift_codegen::verify_function(
                        function,
                        &cranelift_codegen::settings::Flags::new(
                            cranelift_codegen::settings::builder(),
                        ),
                    )
                    .expect("wrong fresh target retains valid CLIF");
                }
                _ => {
                    let function = &mut draft.context.func;
                    let budget = function
                        .dfg
                        .block_params(function.layout.blocks().next().unwrap())[5];
                    let store = draft
                        .exits
                        .iter()
                        .find(|exit| exit.block == deopt)
                        .unwrap()
                        .scalar_stores
                        .iter()
                        .find(|(offset, _)| *offset == 0)
                        .unwrap()
                        .1;
                    let paid = FuncCursor::new(function)
                        .at_inst(store)
                        .ins()
                        .iadd_imm(budget, -1);
                    function.dfg.inst_args_mut(store)[0] = paid;
                }
            }
            assert!(
                draft.before_instruction_schema().is_ok(),
                "mutation retains semantic packet: {mutation}"
            );
            assert!(
                verify_body(&draft, identity).is_none(),
                "canonical input mutation {mutation}"
            );
        }
    }

    #[test]
    fn guard_free_heads_unpack_at_the_original_unpaid_label() {
        for head in ["plain_return", "plain_call"] {
            let (draft, identity) = draft("jit_machine_child", head);
            assert!(
                verify_body(&draft, identity).is_some(),
                "guard-free head {head}"
            );
            let source = draft
                .execution
                .iter()
                .find(|ir| ir.source.entry.0 == identity.entry_label())
                .unwrap()
                .instructions()
                .first()
                .unwrap()
                .source;
            let bifs = BifTable::new();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "jit_machine_child",
            ))
            .unwrap();
            let module = dreamvm_ir::lower(&beam, &bifs).unwrap();
            assert!(matches!(
                module.instructions[source.offset.index()],
                dreamvm_ir::Instruction::Label { .. }
            ));
            assert!(
                draft
                    .canonical_inputs
                    .iter()
                    .any(|input| input.source == source)
            );
            let publication = draft
                .publications
                .iter()
                .find(|publication| publication.source == source)
                .unwrap();
            assert_eq!(
                publication.reduction,
                dreamvm_native_statepoint::StatepointReductionRule::NoAdditionalCharge
            );
            assert!(!draft.debits.iter().any(|debit| debit.source == source));
            let debit = draft
                .debits
                .iter()
                .find(|debit| debit.source.function == source.function)
                .unwrap();
            assert_ne!(debit.amount, 0);
        }
    }

    #[test]
    fn payload_parent_encoding_and_pop_state_are_independent() {
        for mutation in 0..4 {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let parent = &draft.parent_restores[0];
            let source = parent.source;
            let term_load = parent.term_load;
            match mutation {
                0 | 3 => {
                    let function = &mut draft.context.func;
                    let packed = definition(function, draft.parents[0].saved_word).unwrap();
                    let inst = if mutation == 0 {
                        packed
                    } else {
                        definition(function, function.dfg.inst_args(packed)[0]).unwrap()
                    };
                    let wrong = FuncCursor::new(function).at_inst(inst).ins().iconst(
                        I64,
                        if mutation == 0 {
                            dreamvm_term::fixnum::NIL_WORD as i64
                        } else {
                            2
                        },
                    );
                    function.dfg.inst_args_mut(inst)[1] = wrong;
                }
                1 => {
                    draft.parent_restores[0].dispatch_branch = term_load;
                }
                _ => {
                    let exit = draft
                        .exits
                        .iter()
                        .find(|exit| exit.source == source && exit.exit as u32 != 0)
                        .unwrap();
                    let store = exit
                        .scalar_stores
                        .iter()
                        .find(|(offset, _)| *offset == 24)
                        .unwrap()
                        .1;
                    let function = &mut draft.context.func;
                    let original = function.dfg.inst_args(store)[0];
                    let popped = FuncCursor::new(function)
                        .at_inst(store)
                        .ins()
                        .iadd_imm(original, -1);
                    function.dfg.inst_args_mut(store)[0] = popped;
                }
            }
            assert!(
                draft.before_instruction_schema().is_ok(),
                "mutation retains semantic packet: {mutation}"
            );
            cranelift_codegen::verify_function(
                &draft.context.func,
                &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
            )
            .expect("parent mutation retains valid CLIF");
            assert!(
                verify_body(&draft, identity).is_none(),
                "parent mutation {mutation}"
            );
        }
    }

    #[test]
    fn parent_induction_requires_original_entry_bounds() {
        for mutation in 0..4 {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let function = &mut draft.context.func;
            let entry = function.layout.blocks().next().unwrap();
            let params = function.dfg.block_params(entry).to_vec();
            let branch = function.layout.last_inst(entry).unwrap();
            let bounded = definition(function, function.dfg.inst_args(branch)[0]).unwrap();
            let condition = function.dfg.inst_args(bounded)[usize::from(mutation >= 2)];
            let compare = definition(function, condition).unwrap();
            if mutation % 2 == 0 {
                let InstructionData::IntCompare { cond, .. } = &mut function.dfg.insts[compare]
                else {
                    unreachable!()
                };
                *cond = IntCC::UnsignedGreaterThanOrEqual;
            } else {
                let value = if mutation == 1 {
                    FuncCursor::new(function)
                        .at_inst(compare)
                        .ins()
                        .iconst(I64, -1)
                } else {
                    params[9]
                };
                function.dfg.inst_args_mut(compare)[1] = value;
            }
            cranelift_codegen::verify_function(
                function,
                &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
            )
            .expect("entry-bound mutation retains valid CLIF");
            assert!(
                verify_body(&draft, identity).is_none(),
                "mutation {mutation}"
            );
        }
    }

    #[test]
    fn parent_induction_requires_strict_push_guard_and_exact_increment() {
        for mutation in 0..4 {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let update = draft.parents[0].count_update;
            let function = &mut draft.context.func;
            let entry = function.layout.blocks().next().unwrap();
            let capacity = function.dfg.block_params(entry)[3];
            let count = function.dfg.inst_args(update)[0];
            let branch = function
                .layout
                .blocks()
                .filter_map(|block| function.layout.last_inst(block))
                .find(|branch| {
                    matches!(function.dfg.insts[*branch], InstructionData::Brif { arg, .. }
                        if comparison(function, arg, IntCC::UnsignedLessThan, count, capacity))
                })
                .unwrap();
            match mutation {
                0 => {
                    let compare = definition(function, function.dfg.inst_args(branch)[0]).unwrap();
                    let InstructionData::IntCompare { cond, .. } = &mut function.dfg.insts[compare]
                    else {
                        unreachable!()
                    };
                    *cond = IntCC::UnsignedLessThanOrEqual;
                }
                1 => {
                    let wrong = FuncCursor::new(function)
                        .at_inst(update)
                        .ins()
                        .iconst(I64, 2);
                    function.dfg.inst_args_mut(update)[1] = wrong;
                }
                2 => {
                    let InstructionData::Brif { blocks, .. } = &mut function.dfg.insts[branch]
                    else {
                        unreachable!()
                    };
                    blocks[1] = blocks[0];
                }
                _ => {
                    let always = FuncCursor::new(function)
                        .at_inst(branch)
                        .ins()
                        .iconst(I8, 1);
                    function.dfg.inst_args_mut(branch)[0] = always;
                }
            }
            cranelift_codegen::verify_function(
                function,
                &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
            )
            .expect("push mutation retains valid CLIF");
            assert!(
                verify_body(&draft, identity).is_none(),
                "mutation {mutation}"
            );
        }
    }

    #[test]
    fn parent_pop_requires_positive_current_count_and_exact_decrement() {
        for mutation in 0..7 {
            let (mut draft, identity) = draft("fib", "fib");
            assert!(verify_body(&draft, identity).is_some());
            let parent = &draft.parent_restores[0];
            let loads = [parent.term_load, parent.coordinate_load];
            let function = &mut draft.context.func;
            let address = definition(function, function.dfg.inst_args(loads[0])[0]).unwrap();
            let scale = definition(function, function.dfg.inst_args(address)[1]).unwrap();
            let index = function.dfg.inst_args(scale)[0];
            let decrement = definition(function, index).unwrap();
            let count = function.dfg.inst_args(decrement)[0];
            let branch = function
                .layout
                .blocks()
                .filter_map(|block| function.layout.last_inst(block))
                .find(|branch| {
                    matches!(function.dfg.insts[*branch], InstructionData::Brif { arg, .. }
                        if compared_constant(function, arg, IntCC::NotEqual, count, 0))
                })
                .unwrap();
            match mutation {
                0 => {
                    let compare = definition(function, function.dfg.inst_args(branch)[0]).unwrap();
                    let InstructionData::IntCompare { cond, .. } = &mut function.dfg.insts[compare]
                    else {
                        unreachable!()
                    };
                    *cond = IntCC::Equal;
                }
                1 => {
                    let always = FuncCursor::new(function)
                        .at_inst(branch)
                        .ins()
                        .iconst(I8, 1);
                    function.dfg.inst_args_mut(branch)[0] = always;
                }
                2 => {
                    let InstructionData::Brif { blocks, .. } = &mut function.dfg.insts[branch]
                    else {
                        unreachable!()
                    };
                    blocks[1] = blocks[0];
                }
                3 => {
                    let wrong = FuncCursor::new(function)
                        .at_inst(decrement)
                        .ins()
                        .iconst(I64, -2);
                    function.dfg.inst_args_mut(decrement)[1] = wrong;
                }
                4 => function.dfg.inst_args_mut(scale)[0] = count,
                5 => {
                    let entry = function.layout.blocks().next().unwrap();
                    function.dfg.inst_args_mut(decrement)[0] = function.dfg.block_params(entry)[9];
                }
                _ => {
                    // Move the real address and reads before the same guard,
                    // and update the emitter locator to match the new layout.
                    // Neither that locator nor valid SSA authorizes the reads.
                    let owner = function.layout.inst_block(branch).unwrap();
                    let count = function.dfg.resolve_aliases(count);
                    function.dfg.inst_args_mut(decrement)[0] = count;
                    let minus_one =
                        definition(function, function.dfg.inst_args(decrement)[1]).unwrap();
                    let record_bytes =
                        definition(function, function.dfg.inst_args(scale)[1]).unwrap();
                    for inst in [
                        minus_one,
                        decrement,
                        record_bytes,
                        scale,
                        address,
                        loads[0],
                        loads[1],
                    ] {
                        function.layout.remove_inst(inst);
                        function.layout.insert_inst(inst, branch);
                    }
                    draft.parent_restores[0].block = owner;
                }
            }
            cranelift_codegen::verify_function(
                function,
                &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
            )
            .expect("pop mutation retains valid CLIF");
            assert!(
                verify_body(&draft, identity).is_none(),
                "mutation {mutation}"
            );
        }
    }

    #[test]
    fn unreachable_parent_pop_cannot_invent_an_entry_bound() {
        let (mut draft, identity) = draft("fib", "fib");
        assert!(verify_body(&draft, identity).is_some());
        let load = draft.parent_restores[0].term_load;
        let restore = draft.parent_restores[0].block;
        let function = &mut draft.context.func;
        let cfg = ControlFlowGraph::with_function(function);
        let branch = cfg.pred_iter(restore).next().unwrap().inst;
        let InstructionData::Brif { blocks, .. } = &mut function.dfg.insts[branch] else {
            unreachable!()
        };
        blocks[0] = blocks[1];
        let entry = function.layout.blocks().next().unwrap();
        let params = function.dfg.block_params(entry);
        let cfg = ControlFlowGraph::with_function(function);
        let dom = DominatorTree::with_function(function, &cfg);
        assert!(!parent_address(
            function,
            &cfg,
            &dom,
            load,
            function.dfg.inst_args(load)[0],
            params,
            true,
        ));
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn parent_induction_rejects_changed_reload_or_child_count() {
        for child in [false, true] {
            let (mut draft, identity) = if child {
                draft("jit_callext_a", "run")
            } else {
                draft("fib", "fib")
            };
            assert!(verify_body(&draft, identity).is_some());
            if child {
                let function = &mut draft.context.func;
                let entry = function.layout.blocks().next().unwrap();
                let params = function.dfg.block_params(entry).to_vec();
                let call = machine_call(function);
                let (store, _) = last_store(function, call, params[4], 24).unwrap();
                function.dfg.inst_args_mut(store)[0] = params[5];
            } else {
                let reload = draft.publications[0].reload_parent_count;
                let InstructionData::Load { offset, .. } =
                    &mut draft.context.func.dfg.insts[reload]
                else {
                    unreachable!()
                };
                *offset = 0.into();
            }
            cranelift_codegen::verify_function(
                &draft.context.func,
                &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
            )
            .expect("count mutation retains valid CLIF");
            assert!(verify_body(&draft, identity).is_none(), "child {child}");
        }
    }

    #[test]
    fn scalar_leaf_cannot_add_a_small_only_entry_refusal() {
        let (mut draft, identity) = draft("jit_callext_b", "add");
        let function = &draft.context.func;
        let params = function
            .dfg
            .block_params(function.layout.blocks().next().unwrap())
            .to_vec();
        let cfg = ControlFlowGraph::with_function(function);
        let branch = cfg
            .pred_iter(draft.refusal.block)
            .find_map(|pred| {
                let InstructionData::Brif { arg, .. } = function.dfg.insts[pred.inst] else {
                    return None;
                };
                compared_constant(function, arg, IntCC::Equal, params[9], 0).then_some(pred.inst)
            })
            .unwrap();
        let condition = function.dfg.inst_args(branch)[0];
        let function = &mut draft.context.func;
        let mut cursor = FuncCursor::new(function).at_inst(branch);
        let word = cursor.ins().load(I64, MemFlagsData::new(), params[0], 0);
        let tag = cursor
            .ins()
            .band_imm(word, dreamvm_term::fixnum::TAG_MASK as i64);
        let small =
            cursor
                .ins()
                .icmp_imm(IntCC::Equal, tag, dreamvm_term::fixnum::SMALL_TAG as i64);
        let restricted = cursor.ins().band(condition, small);
        function.dfg.inst_args_mut(branch)[0] = restricted;
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn a_later_debit_cannot_restart_from_the_invocation_budget() {
        let (mut draft, identity) = draft("fib", "fib");
        let function = &draft.context.func;
        let initial = function
            .dfg
            .block_params(function.layout.blocks().next().unwrap())[5];
        let debit = draft
            .debits
            .iter()
            .find(|debit| {
                !same(
                    function,
                    function.dfg.inst_args(debit.instruction)[0],
                    initial,
                )
            })
            .unwrap()
            .instruction;
        draft.context.func.dfg.inst_args_mut(debit)[0] = initial;
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn numeric_deopt_cannot_relay_into_ordinary_refusal() {
        use cranelift_codegen::ir::BlockCall;
        let (mut draft, identity) = draft("jit_callext_b", "add");
        assert!(verify_body(&draft, identity).is_some());
        let function = &draft.context.func;
        let entry = function.layout.blocks().next().unwrap();
        let params = function.dfg.block_params(entry).to_vec();
        let cfg = ControlFlowGraph::with_function(function);
        let fresh = verify_refusal_frontier(&draft, &params, &cfg).unwrap();
        let entry_source = draft
            .execution
            .iter()
            .find(|ir| ir.source.entry.0 == identity.entry_label())
            .unwrap()
            .instructions()
            .first()
            .unwrap()
            .source;
        let input = draft
            .canonical_inputs
            .iter()
            .find(|input| input.input_block == fresh && input.source == entry_source)
            .expect("actual fresh canonical input");
        let word = function.dfg.inst_results(input.loads[0])[0];
        assert_eq!(function.layout.inst_block(input.loads[0]), Some(fresh));
        assert!(same(
            function,
            loaded(function, word, 0).unwrap(),
            params[0]
        ));
        let guard = (fresh, function.layout.last_inst(fresh).unwrap());
        assert_eq!(
            small_word_branch(function, guard.1, word).unwrap()[1],
            input.deopt
        );
        let state = draft.scalar_entries[&guard.0];
        assert!(same(function, state[0], params[5]));
        assert!(same(function, state[1], params[9]));
        let refusal_state = draft.scalar_entries[&draft.refusal.block];
        let function = &mut draft.context.func;
        let arguments: Vec<_> = function
            .dfg
            .block_params(draft.refusal.block)
            .iter()
            .map(|param| {
                let slot = (0..2)
                    .find(|slot| same(function, *param, refusal_state[*slot]))
                    .expect("refusal carries only scalar entry phis");
                state[slot].into()
            })
            .collect();
        let relay = function.dfg.make_block();
        function.layout.append_block(relay);
        FuncCursor::new(function)
            .at_bottom(relay)
            .ins()
            .jump(draft.refusal.block, &arguments);
        draft.scalar_entries.insert(relay, state);
        let edge = BlockCall::new(relay, [], &mut function.dfg.value_lists);
        let InstructionData::Brif { blocks, .. } = &mut function.dfg.insts[guard.1] else {
            unreachable!()
        };
        blocks[1] = edge;
        assert!(
            scalar_flow::verify(&draft, &params, None).is_some(),
            "relay retains valid scalar flow"
        );
        cranelift_codegen::verify_function(
            &draft.context.func,
            &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
        )
        .expect("relay mutation is well-formed CLIF");
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn late_refusal_cannot_rejoin_unchanged_input_fallback() {
        let (mut draft, identity) = draft("fib", "fib");
        assert!(verify_body(&draft, identity).is_some());
        let function = &mut draft.context.func;
        let jump = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .find(|inst| {
                matches!(function.dfg.insts[*inst], InstructionData::Jump { destination, .. }
                if destination.block(&function.dfg.value_lists) == draft.defensive_refusal.block)
            })
            .unwrap();
        let replacement = FuncCursor::new(function)
            .at_inst(jump)
            .ins()
            .jump(draft.refusal.block, &[]);
        function.layout.remove_inst(jump);
        assert!(function.layout.inst_block(replacement).is_some());
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn refusal_cannot_substitute_an_unqualified_phi() {
        let (mut draft, identity) = draft("fib", "fib");
        assert!(verify_body(&draft, identity).is_some());
        let function = &mut draft.context.func;
        let phi = function.dfg.append_block_param(draft.refusal.block, I64);
        function.dfg.inst_args_mut(draft.refusal.scalar_stores[0].1)[0] = phi;
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn unused_stack_declarations_cannot_change_the_native_frame() {
        let (mut draft, identity) = draft("fib", "fib");
        assert!(verify_body(&draft, identity).is_some());
        draft
            .context
            .func
            .create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                1 << 20,
                3,
            ));
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn real_closed_child_and_repeating_caller_close_the_memory_inventory() {
        for (fixture, head) in [
            ("fib", "fib"),
            ("jit_callext_a", "run"),
            ("jit_retained_recursive", "hold"),
        ] {
            let (draft, identity) = draft(fixture, head);
            assert!(verify_body(&draft, identity).is_some(), "{fixture}:{head}");
        }
    }

    #[test]
    fn every_call_like_opcode_and_detached_call_is_accounted_for() {
        for opcode in [
            Opcode::Call,
            Opcode::ReturnCall,
            Opcode::ReturnCallIndirect,
            Opcode::TryCall,
            Opcode::TryCallIndirect,
            Opcode::StackSwitch,
        ] {
            let (mut draft, identity) = draft("jit_callext_a", "run");
            let call = machine_call(&draft.context.func);
            let InstructionData::CallIndirect { opcode: actual, .. } =
                &mut draft.context.func.dfg.insts[call]
            else {
                unreachable!()
            };
            *actual = opcode;
            assert!(verify_body(&draft, identity).is_none(), "{opcode:?}");
        }
        let (mut draft, identity) = draft("jit_callext_a", "run");
        let call = machine_call(&draft.context.func);
        draft.context.func.layout.remove_inst(call);
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn aliases_narrow_stores_and_atomic_stores_refuse_in_every_body() {
        for (fixture, head) in [("fib", "fib"), ("jit_callext_a", "run")] {
            for mutation in 0..3 {
                let (mut draft, identity) = draft(fixture, head);
                let function = &mut draft.context.func;
                let entry = function.layout.blocks().next().unwrap();
                let code = function.dfg.block_params(entry)[11];
                let terminal = function.layout.last_inst(draft.refusal.block).unwrap();
                let mut cursor = FuncCursor::new(function).at_inst(terminal);
                let value = cursor.ins().iconst(I64, 0);
                let alias = cursor.ins().iadd_imm(code, 8);
                match mutation {
                    0 => {
                        cursor.ins().store(MemFlagsData::new(), value, alias, 0);
                    }
                    1 => {
                        cursor.ins().istore8(MemFlagsData::new(), value, code, 0);
                    }
                    _ => {
                        cursor.ins().atomic_store(MemFlagsData::new(), value, code);
                    }
                }
                assert!(
                    verify_body(&draft, identity).is_none(),
                    "{fixture}, mutation {mutation}"
                );
            }
        }
    }

    #[test]
    fn hoisted_epoch_and_unguarded_target_dereference_refuse() {
        for move_epoch in [true, false] {
            let (mut draft, identity) = draft("jit_callext_a", "run");
            let function = &mut draft.context.func;
            let call = machine_call(function);
            let params = function.dfg.inst_args(call).to_vec();
            let target_load = definition(function, params[0]).unwrap();
            let moved = if move_epoch {
                function
                    .layout
                    .blocks()
                    .flat_map(|block| function.layout.block_insts(block))
                    .filter(|inst| {
                        function.dfg.insts[*inst].opcode() == Opcode::AtomicLoad
                            && inst.as_u32() < call.as_u32()
                    })
                    .max_by_key(|inst| inst.as_u32())
                    .unwrap()
            } else {
                target_load
            };
            let first = function
                .layout
                .first_inst(function.layout.blocks().next().unwrap())
                .unwrap();
            function.layout.remove_inst(moved);
            function.layout.insert_inst(moved, first);
            assert!(verify_body(&draft, identity).is_none());
        }
    }

    #[test]
    fn pre_call_result_and_budget_reads_cannot_settle_a_child() {
        for budget in [false, true] {
            let (mut draft, identity) = draft("jit_callext_a", "run");
            let function = &mut draft.context.func;
            let call = machine_call(function);
            let terminal = function
                .layout
                .last_inst(function.layout.inst_block(call).unwrap())
                .unwrap();
            let InstructionData::Brif { blocks, .. } = function.dfg.insts[terminal] else {
                unreachable!()
            };
            let success = blocks[0].block(&function.dfg.value_lists);
            let returned = function.layout.last_inst(success).unwrap();
            let entry = function.layout.blocks().next().unwrap();
            let base = function.dfg.block_params(entry)[if budget { 4 } else { 0 }];
            let (_, value) = last_store(function, returned, base, 0).unwrap();
            let load = definition(function, value).unwrap();
            let entered = function.layout.prev_inst(call).unwrap();
            function.layout.remove_inst(load);
            function.layout.insert_inst(load, entered);
            assert!(verify_body(&draft, identity).is_none());
        }
    }

    #[test]
    fn parent_record_base_and_width_are_not_emitter_authority() {
        let (mut draft, identity) = draft("fib", "fib");
        let store = draft.parents[0].term_store;
        let entry = draft.context.func.layout.blocks().next().unwrap();
        let code = draft.context.func.dfg.block_params(entry)[11];
        let address = draft.context.func.dfg.inst_args(store)[1];
        let add = definition(&draft.context.func, address).unwrap();
        draft.context.func.dfg.inst_args_mut(add)[0] = code;
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn designated_call_operands_offsets_signature_and_flags_cannot_drift() {
        for mutation in 0..4 {
            let (mut draft, identity) = draft("jit_callext_a", "run");
            let function = &mut draft.context.func;
            let call = machine_call(function);
            let entry_load = definition(function, function.dfg.inst_args(call)[0]).unwrap();
            match mutation {
                0 => {
                    function.dfg.inst_args_mut(call)[0] = function.dfg.inst_args(call)[1];
                }
                1 => {
                    let InstructionData::Load { offset, .. } = &mut function.dfg.insts[entry_load]
                    else {
                        unreachable!()
                    };
                    *offset = (i32::from(*offset) + 8).into();
                }
                2 => {
                    let InstructionData::CallIndirect { sig_ref, .. } = function.dfg.insts[call]
                    else {
                        unreachable!()
                    };
                    function.dfg.signatures[sig_ref].params[1] = AbiParam::new(I32);
                }
                _ => {
                    let changed = function
                        .dfg
                        .mem_flags
                        .insert(
                            MemFlagsData::new()
                                .with_endianness(cranelift_codegen::ir::Endianness::Big),
                        )
                        .unwrap();
                    let InstructionData::Load { flags, .. } = &mut function.dfg.insts[entry_load]
                    else {
                        unreachable!()
                    };
                    *flags = changed;
                }
            }
            assert!(
                verify_body(&draft, identity).is_none(),
                "mutation {mutation}"
            );
        }
    }

    #[test]
    fn every_private_child_body_argument_is_authenticated() {
        for index in 1..14 {
            let (mut draft, identity) = draft("jit_callext_a", "run");
            let function = &mut draft.context.func;
            let call = machine_call(function);
            let wrong = FuncCursor::new(function)
                .at_inst(call)
                .ins()
                .iconst(I64, i64::MIN);
            function.dfg.inst_args_mut(call)[index] = wrong;
            assert!(verify_body(&draft, identity).is_none(), "argument {index}");
        }
    }

    #[test]
    fn admission_cannot_mutate_the_caller_before_guard_refusal() {
        let (mut draft, identity) = draft("jit_callext_a", "run");
        let call = machine_call(&draft.context.func);
        let InstructionData::CallIndirect { .. } = draft.context.func.dfg.insts[call] else {
            unreachable!()
        };
        let source = draft
            .execution
            .iter()
            .flat_map(|ir| ir.instructions())
            .find(|node| {
                node.actions().iter().any(|action| {
                    matches!(
                        action.kind,
                        ControlFlowEdgeKind::CallReturn {
                            target: CallTarget::External { .. }
                        }
                    )
                })
            })
            .unwrap()
            .source;
        let start = draft
            .publications
            .iter()
            .find(|site| site.source == source)
            .unwrap()
            .resume_target;
        let function = &mut draft.context.func;
        let parent_x = function
            .dfg
            .block_params(function.layout.blocks().next().unwrap())[0];
        let first = function.layout.first_inst(start).unwrap();
        let mut cursor = FuncCursor::new(function).at_inst(first);
        let nil = cursor
            .ins()
            .iconst(I64, dreamvm_term::fixnum::NIL_WORD as i64);
        cursor.ins().store(MemFlagsData::new(), nil, parent_x, 0);
        assert!(verify_body(&draft, identity).is_none());
    }

    #[test]
    fn wrapper_headers_returns_and_memory_are_a_closed_shape() {
        use cranelift_codegen::settings;
        use cranelift_module::{Linkage, Module, default_libcall_names};
        use cranelift_object::{ObjectBuilder, ObjectModule};
        for mutation in 0..13 {
            let (body, identity) = draft("fib", "fib");
            let isa = cranelift_native::builder()
                .unwrap()
                .finish(settings::Flags::new(settings::builder()))
                .unwrap();
            let mut object = ObjectModule::new(
                ObjectBuilder::new(isa, "child-proof", default_libcall_names()).unwrap(),
            );
            let body = object
                .declare_function("body", Linkage::Local, &body.context.func.signature)
                .unwrap();
            let mut adapter =
                crate::execution_word_lowering::entry_adapter::emit_integer_entry_adapter(
                    &mut object,
                    body,
                    "entry",
                )
                .unwrap();
            let identity = NativeFunctionIdentity::new(
                identity.entry_label(),
                NativeFunctionRole::ExecutionWordIntegerEntry,
            );
            assert!(verify_entry(&adapter.context.func, identity).is_some());
            let function = &mut adapter.context.func;
            let call = adapter.body_call;
            let returned = function.layout.next_inst(call).unwrap();
            match mutation {
                0 => {
                    let value = FuncCursor::new(function)
                        .at_inst(returned)
                        .ins()
                        .iconst(I32, 0);
                    function.dfg.inst_args_mut(returned)[0] = value;
                }
                1 => {
                    let value = FuncCursor::new(function)
                        .at_inst(returned)
                        .ins()
                        .iconst(I32, 0);
                    let extra = FuncCursor::new(function)
                        .at_inst(returned)
                        .ins()
                        .return_(&[value]);
                    function.layout.remove_inst(extra);
                }
                2 => {
                    let code = function.dfg.inst_args(call)[11];
                    let mut cursor = FuncCursor::new(function).at_inst(call);
                    let value = cursor.ins().iconst(I64, 0);
                    cursor.ins().store(MemFlagsData::new(), value, code, 0);
                }
                3 => {
                    let headers = function.layout.blocks().nth(1).unwrap();
                    let branch = function.layout.last_inst(headers).unwrap();
                    let value = FuncCursor::new(function)
                        .at_inst(branch)
                        .ins()
                        .iconst(cranelift_codegen::ir::types::I8, 1);
                    function.dfg.inst_args_mut(branch)[0] = value;
                }
                11 => {
                    let entry = function.layout.blocks().next().unwrap();
                    let branch = function.layout.last_inst(entry).unwrap();
                    assert_eq!(function.dfg.insts[branch].opcode(), Opcode::Brif);
                    function.layout.remove_inst(branch);
                }
                12 => {
                    use dreamvm_native_code::{AbiHeader, AbiVersion};
                    let headers = function.layout.blocks().nth(1).unwrap();
                    let minor = function
                        .layout
                        .block_insts(headers)
                        .find_map(|inst| match function.dfg.insts[inst] {
                            InstructionData::Load { offset, .. }
                                if i32::from(offset)
                                    == (AbiHeader::version_offset() + AbiVersion::minor_offset())
                                        as i32 =>
                            {
                                function.dfg.inst_results(inst).first().copied()
                            }
                            _ => None,
                        })
                        .unwrap();
                    let compare = function
                        .layout
                        .block_insts(headers)
                        .find(|inst| {
                            matches!(function.dfg.insts[*inst], InstructionData::IntCompare {
                                opcode: Opcode::Icmp,
                                cond: IntCC::Equal,
                                args,
                            } if same(function, args[0], minor)
                                && constant(function, args[1]) == Some(2))
                        })
                        .unwrap();
                    let immediate =
                        definition(function, function.dfg.inst_args(compare)[1]).unwrap();
                    let InstructionData::UnaryImm {
                        opcode: Opcode::Iconst,
                        imm,
                    } = &mut function.dfg.insts[immediate]
                    else {
                        unreachable!()
                    };
                    *imm = 1_i64.into();
                }
                10 => {
                    function.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                        cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                        1 << 20,
                        3,
                    ));
                }
                _ => insert_effect(function, call, (mutation - 4) % 3, mutation >= 7),
            }
            assert!(
                verify_entry(function, identity).is_none(),
                "mutation {mutation}"
            );
        }
    }
}

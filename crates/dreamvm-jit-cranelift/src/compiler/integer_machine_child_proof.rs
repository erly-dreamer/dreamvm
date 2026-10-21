//! Independent completed-CLIF qualification for the private integer ABI 2.1.
//! Emitter labels or a declared import graph do not authorize a pointer call.
use super::*;
use core::mem::offset_of;
use std::hash::{Hash, Hasher};
use crate::execution_word_lowering::{IntegerBodyDraft, entry_adapter::{
    CodePrefix, FramePrefix, MachineChildReceipt, MachineChildTarget, RuntimePrefix,
}};
use cranelift_codegen::{dominator_tree::DominatorTree, flowgraph::ControlFlowGraph};
use cranelift_codegen::ir::{Inst, InstructionData, Opcode, ValueDef};
use dreamvm_ir::{CallTarget, ControlFlowEdgeKind, InstructionReachability, InstructionSource};
use dreamvm_native_code::{ArtifactKeyDigest, Fingerprint};
use sha2::{Digest, Sha256};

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
    fn write(&mut self, bytes: &[u8]) { self.0.update(bytes); }
    fn finish(&self) -> u64 {
        u64::from_le_bytes(self.0.clone().finalize()[..8].try_into().expect("SHA256 has eight bytes"))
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
        { return None; }
        Some(IntegerMachineChildObjectProof { key, object: Fingerprint::new(Sha256::digest(bytes).into()) })
    }
}
impl IntegerMachineChildObjectProof {
    pub(crate) fn matches(&self, artifact: &StaticModuleArtifact) -> bool {
        self.key == artifact.manifest.key().digest()
            && self.object == Fingerprint::new(Sha256::digest(&artifact.object).into())
    }
    pub(crate) fn commitment(self) -> (ArtifactKeyDigest, Fingerprint) { (self.key, self.object) }
}
fn same(function: &Function, a: Value, b: Value) -> bool {
    function.dfg.resolve_aliases(a) == function.dfg.resolve_aliases(b)
}
fn constant(function: &Function, value: Value) -> Option<u64> {
    let ValueDef::Result(inst, _) = function.dfg.value_def(function.dfg.resolve_aliases(value)) else { return None; };
    match function.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits() as u64),
        _ => None,
    }
}
fn loaded(function: &Function, value: Value, offset: usize) -> Option<Value> {
    if function.dfg.value_type(value) != I64 { return None; }
    let ValueDef::Result(inst, _) = function.dfg.value_def(function.dfg.resolve_aliases(value)) else { return None; };
    match function.dfg.insts[inst] {
        InstructionData::Load { opcode: Opcode::Load, arg, offset: actual, .. }
            if i32::from(actual) == offset as i32 => Some(arg),
        _ => None,
    }
}
fn last_store(function: &Function, call: Inst, base: Value, offset: usize) -> Option<(Inst, Value)> {
    let block = function.layout.inst_block(call)?;
    function.layout.block_insts(block).take_while(|inst| *inst != call).filter_map(|inst| {
        match function.dfg.insts[inst] {
            InstructionData::Store { opcode: Opcode::Store, args, offset: actual, .. }
                if same(function, args[1], base) && i32::from(actual) == offset as i32 => Some((inst, args[0])),
            _ => None,
        }
    }).last()
}
fn has_guard(
    function: &Function, dom: &DominatorTree, call: Inst, fallback: Block,
    condition: IntCC, left: Value, right: Option<Value>, immediate: Option<u64>,
) -> bool {
    function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).any(|branch| {
        let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[branch] else { return false; };
        if blocks[1].block(&function.dfg.value_lists) != fallback
            || !dom.dominates(branch, call, &function.layout)
            || !dom.dominates(blocks[0].block(&function.dfg.value_lists), call, &function.layout)
            || cycle_bypasses(function, call, function.layout.inst_block(branch).expect("layout branch belongs to a block"))
        { return false; }
        let ValueDef::Result(compare, _) = function.dfg.value_def(function.dfg.resolve_aliases(arg)) else { return false; };
        let InstructionData::IntCompare { opcode: Opcode::Icmp, args, cond } = function.dfg.insts[compare] else { return false; };
        cond == condition && same(function, args[0], left)
            && (right.is_some_and(|value| same(function, args[1], value))
                || immediate.is_some_and(|value| constant(function, args[1]) == Some(value)))
    })
}
fn cycle_bypasses(function: &Function, call: Inst, guard: Block) -> bool {
    let cfg = ControlFlowGraph::with_function(function);
    let Some(start) = function.layout.inst_block(call) else { return true; };
    let mut pending: Vec<_> = cfg.succ_iter(start).collect();
    let mut visited = BTreeSet::new();
    while let Some(block) = pending.pop() {
        if block == guard { continue; }
        if block == start { return true; }
        if visited.insert(block) { pending.extend(cfg.succ_iter(block)); }
    }
    false
}
fn inventory(function: &Function) -> impl Iterator<Item = (Inst, Opcode)> + '_ {
    (0..function.dfg.num_insts()).map(|index| {
        let inst = Inst::from_u32(u32::try_from(index).expect("DFG entity fits its index"));
        (inst, function.dfg.insts[inst].opcode())
    }).filter(|(_, opcode)| opcode.is_call())
}

pub(crate) fn verify_body(
    draft: &IntegerBodyDraft,
    identity: NativeFunctionIdentity,
) -> Option<VerifiedIntegerMachineChildClif> {
    draft.before_instruction_schema().ok()?;
    let function = &draft.context.func;
    let entry_block = function.layout.blocks().next()?;
    let params = function.dfg.block_params(entry_block);
    if params.len() != 13 || identity.role() != NativeFunctionRole::ExecutionWordIntegerBody { return None; }
    let mut external = draft.execution.iter().flat_map(|ir| ir.instructions()).flat_map(|node| {
        node.actions().iter().filter_map(move |action| match &action.kind {
            ControlFlowEdgeKind::CallReturn { target: CallTarget::External { target } } => Some((node.source, target.arity, false)),
            ControlFlowEdgeKind::TailTransfer { target: CallTarget::External { target } } => Some((node.source, target.arity, true)),
            _ => None,
        })
    });
    let expected = match (external.next(), external.next()) {
        (Some((source, arity, false)), None) if (1..=2).contains(&arity) => Some((source, arity)),
        _ => None,
    };
    let mut calls = inventory(function);
    let call = calls.next();
    if calls.next().is_some() { return None; }
    let mut returns: BTreeSet<_> = draft.exits.iter().filter_map(|exit| function.layout.last_inst(exit.block)).collect();
    returns.insert(function.layout.last_inst(draft.refusal.block)?);
    match (expected, call) {
        (None, None) => {}
        (Some((source, arity)), Some((call, Opcode::CallIndirect))) => {
            returns.insert(verify_call(draft, function, params, source, arity, call)?);
        }
        _ => return None,
    }
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        if function.dfg.insts[inst].opcode() == Opcode::Return && !returns.contains(&inst) { return None; }
    }
    Some(VerifiedIntegerMachineChildClif { identity, stencil: stencil_digest(function) })
}

fn verify_call(
    draft: &IntegerBodyDraft, function: &Function, params: &[Value],
    source: InstructionSource, arity: u32, call: Inst,
) -> Option<Inst> {
    let cfg = ControlFlowGraph::with_function(function);
    let dom = DominatorTree::with_function(function, &cfg);
    if !dom.dominates(function.layout.blocks().next()?, call, &function.layout) { return None; }
    let fallback = draft.exits.iter().find(|exit| exit.source == source && exit.exit as u32 == 3)?;
    let fallback_return = function.layout.last_inst(fallback.block)?;
    if function.dfg.insts[fallback_return].opcode() != Opcode::Return
        || function.dfg.inst_args(fallback_return).first().and_then(|value| constant(function, *value)) != Some(3)
    { return None; }
    let successor = draft.semantic_site(source)?.actions().iter().find_map(|action| match action.kind {
        ControlFlowEdgeKind::CallReturn { target: CallTarget::External { .. } } => action.target.map(|target| target.source()),
        _ => None,
    })?;
    if successor.function != source.function || successor.offset.index() != source.offset.index().checked_add(1)? { return None; }
    let InstructionData::CallIndirect { opcode: Opcode::CallIndirect, sig_ref, .. } = function.dfg.insts[call] else { return None; };
    let signature = &function.dfg.signatures[sig_ref];
    if signature.params != [AbiParam::new(I64); 3] || signature.returns != [AbiParam::new(I32)] || signature.call_conv != CallConv::SystemV { return None; }
    let args = function.dfg.inst_args(call);
    if args.len() != 4 || !same(function, args[1], params[10]) { return None; }
    let target = loaded(function, args[0], offset_of!(MachineChildTarget<'static>, entry))?;
    if !same(function, loaded(function, target, offset_of!(CodePrefix, target))?, params[11]) { return None; }
    if !same(function, loaded(function, args[2], offset_of!(MachineChildTarget<'static>, code))?, target) { return None; }
    let child = args[3];
    if !same(function, loaded(function, child, offset_of!(FramePrefix, child))?, params[12]) { return None; }
    let call_block = function.layout.inst_block(call)?;
    let mut values = function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).flat_map(|inst| function.dfg.inst_results(inst).iter().copied());
    let receipt = values.find(|value| loaded(function, *value, offset_of!(FramePrefix, receipt)).is_some_and(|base| same(function, base, params[12])))?;
    let field = |offset| function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).flat_map(|inst| function.dfg.inst_results(inst).iter().copied()).find(|value| loaded(function, *value, offset).is_some_and(|base| same(function, base, target)));
    let epoch = field(offset_of!(MachineChildTarget<'static>, epoch))?;
    let view = field(offset_of!(MachineChildTarget<'static>, view))?;
    let debit = field(offset_of!(MachineChildTarget<'static>, debit))?;
    let child_field = |offset| function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).flat_map(|inst| function.dfg.inst_results(inst).iter().copied()).find(|value| loaded(function, *value, offset).is_some_and(|base| same(function, base, child)));
    let x = child_field(offset_of!(FramePrefix, x))?;
    let y = child_field(offset_of!(FramePrefix, y))?;
    let metadata = child_field(offset_of!(FramePrefix, metadata))?;
    let capacity = child_field(offset_of!(FramePrefix, parent_capacity))?;
    let paid = last_store(function, call, metadata, 0)?.1;
    let ValueDef::Result(debit_inst, _) = function.dfg.value_def(paid) else { return None; };
    let InstructionData::Binary { opcode: Opcode::Isub, args: debit_args } = function.dfg.insts[debit_inst] else { return None; };
    if !same(function, debit_args[1], debit) || function.layout.inst_block(debit_inst) != Some(call_block) { return None; }
    let original_remaining = fallback.scalar_stores.iter().find_map(|(offset, inst)| {
        if *offset != 0 { return None; }
        match function.dfg.insts[*inst] { InstructionData::Store { args, .. } => Some(args[0]), _ => None }
    })?;
    if !same(function, debit_args[0], original_remaining) { return None; }
    let guard = |condition, left, right, immediate| has_guard(function, &dom, call, fallback.block, condition, left, right, immediate);
    for value in [target, child, receipt, args[0], args[2], view, debit, x, y, metadata] {
        if !guard(IntCC::NotEqual, value, None, Some(0)) { return None; }
    }
    for (offset, expected) in [
        (offset_of!(MachineChildTarget<'static>, kind), 1),
        (offset_of!(MachineChildTarget<'static>, source), source.offset.index().checked_add(1)? as u64),
        (offset_of!(MachineChildTarget<'static>, successor), successor.offset.index().checked_add(1)? as u64),
    ] { if !guard(IntCC::Equal, field(offset)?, None, Some(expected)) { return None; } }
    if !guard(IntCC::Equal, epoch, Some(params[6]), None)
        || !guard(IntCC::UnsignedLessThanOrEqual, debit, None, Some(i32::MAX as u64))
        || !guard(IntCC::SignedGreaterThan, debit_args[0], Some(debit), None)
        || !guard(IntCC::UnsignedLessThanOrEqual, capacity, None, Some(1 << 20))
    { return None; }
    let current = function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).find_map(|inst| match function.dfg.insts[inst] {
        InstructionData::LoadNoOffset { opcode: Opcode::AtomicLoad, arg, .. } if same(function, arg, params[7]) => function.dfg.inst_results(inst).first().copied(),
        _ => None,
    })?;
    if !guard(IntCC::Equal, current, Some(epoch), None) { return None; }
    let nested = function.layout.blocks().flat_map(|block| function.layout.block_insts(block)).flat_map(|inst| function.dfg.inst_results(inst).iter().copied()).find(|value| loaded(function, *value, offset_of!(CodePrefix, target)).is_some_and(|base| same(function, base, args[2])))?;
    if !guard(IntCC::Equal, nested, None, Some(0)) { return None; }
    for (child_base, parent_base) in [(x, params[0]), (y, params[1]), (metadata, params[4])] {
        if !guard(IntCC::NotEqual, child_base, Some(parent_base), None) { return None; }
    }
    let expected_store = |base, offset, expected| last_store(function, call, base, offset).is_some_and(|(_, value)| same(function, value, expected));
    let immediate_store = |base, offset, expected| last_store(function, call, base, offset).is_some_and(|(_, value)| constant(function, value) == Some(expected));
    for (offset, expected) in [(offset_of!(FramePrefix, reductions), paid), (offset_of!(FramePrefix, observed_interrupt), epoch)] {
        if !expected_store(child, offset, expected) { return None; }
    }
    for offset in [offset_of!(FramePrefix, resume), offset_of!(FramePrefix, parent_count)] {
        if !immediate_store(child, offset, 0) { return None; }
    }
    if !expected_store(metadata, 0, paid) || !expected_store(metadata, 8, epoch)
        || !immediate_store(metadata, 16, 0) || !immediate_store(metadata, 24, 0)
        || !expected_store(params[4], 0, paid)
        || !expected_store(params[4], 8, params[6])
        || !immediate_store(params[4], 16, source.offset.index().checked_add(1)? as u64)
        || !expected_store(receipt, offset_of!(MachineChildReceipt, view), view)
    { return None; }
    let original_parents = fallback.scalar_stores.iter().find_map(|(offset, inst)| {
        if *offset != 24 { return None; }
        match function.dfg.insts[*inst] { InstructionData::Store { args, .. } => Some(args[0]), _ => None }
    })?;
    if !expected_store(params[4], 24, original_parents) { return None; }
    let (entered, value) = last_store(function, call, receipt, offset_of!(MachineChildReceipt, entered))?;
    if constant(function, value) != Some(1) || function.layout.prev_inst(call) != Some(entered) { return None; }
    for index in 0..dreamvm_native_statepoint::INTEGER_RUNNING_X_WORDS {
        let actual = last_store(function, call, x, index * 8)?.1;
        if index < arity as usize {
            let expected = fallback.term_stores.iter().find_map(|(location, _, value)| matches!(location.location, dreamvm_native_statepoint::StatepointLocation::RunningXBank { index: register } if register as usize == index).then_some(*value))?;
            if !same(function, actual, expected) { return None; }
        } else if constant(function, actual) != Some(dreamvm_term::fixnum::NIL_WORD) { return None; }
        if !immediate_store(params[0], index * 8, dreamvm_term::fixnum::NIL_WORD) { return None; }
    }
    let word_proof = dreamvm_term::execution_word_proof();
    let non_value = word_proof.execution_bits(word_proof.non_value());
    let initialized = draft.initialization.iter().find_map(|proof| proof.at(successor))?;
    let node = draft.semantic_site(successor)?;
    let InstructionReachability::Reachable(state) = node.reachability else { return None; };
    let frame_words = match state.frame { dreamvm_ir::FrameState::NoFrame => 0, dreamvm_ir::FrameState::Open { slots } => slots as usize };
    for index in 0..dreamvm_native_statepoint::INTEGER_CURRENT_Y_WORDS {
        if !immediate_store(y, index * 8, non_value) { return None; }
        if index < frame_words && initialized.contains(Register::Y(index as u16)) {
            let expected = fallback.term_stores.iter().find_map(|(location, _, value)| matches!(location.location, dreamvm_native_statepoint::StatepointLocation::ActivationWordSpill { word, .. } if word as usize == index).then_some(*value))?;
            if !expected_store(params[1], index * 8, expected) { return None; }
        } else if !immediate_store(params[1], index * 8, dreamvm_term::fixnum::NIL_WORD) { return None; }
    }
    // No instruction, including an unreachable one, may mutate the immutable
    // target/code cell or any unrelated child-frame or receipt field.
    for index in 0..function.dfg.num_insts() {
        let inst = Inst::from_u32(u32::try_from(index).ok()?);
        if let InstructionData::Store { args: store_args, offset, .. } = function.dfg.insts[inst] {
            let base = store_args[1];
            if same(function, base, target) || same(function, base, params[11]) || same(function, base, args[2]) { return None; }
            if same(function, base, child) && ![
                offset_of!(FramePrefix, reductions), offset_of!(FramePrefix, observed_interrupt),
                offset_of!(FramePrefix, resume), offset_of!(FramePrefix, parent_count),
            ].contains(&(i32::from(offset) as usize)) { return None; }
            if same(function, base, receipt) && ![
                offset_of!(MachineChildReceipt, entered), offset_of!(MachineChildReceipt, view), offset_of!(MachineChildReceipt, status),
            ].contains(&(i32::from(offset) as usize)) { return None; }
        }
    }
    verify_return(function, call, receipt, x, metadata, params, successor, draft)
}

fn verify_return(
    function: &Function, call: Inst, receipt: Value, child_x: Value, child_metadata: Value,
    params: &[Value], successor: InstructionSource, draft: &IntegerBodyDraft,
) -> Option<Inst> {
    let status = *function.dfg.inst_results(call).first()?;
    let block = function.layout.inst_block(call)?;
    let terminal = function.layout.last_inst(block)?;
    let InstructionData::Brif { arg, blocks, .. } = function.dfg.insts[terminal] else { return None; };
    let ValueDef::Result(compare, _) = function.dfg.value_def(arg) else { return None; };
    if !matches!(function.dfg.insts[compare], InstructionData::IntCompare { opcode: Opcode::Icmp, args, cond: IntCC::Equal } if same(function, args[0], status) && constant(function, args[1]) == Some(0)) { return None; }
    let success = blocks[0].block(&function.dfg.value_lists);
    let escape = blocks[1].block(&function.dfg.value_lists);
    let escaped = function.layout.last_inst(escape)?;
    if function.dfg.insts[escaped].opcode() != Opcode::Return || function.dfg.inst_args(escaped) != [status] { return None; }
    if function.layout.block_insts(escape).count() != 2 { return None; }
    let returned = function.layout.last_inst(success)?;
    let InstructionData::Jump { destination, .. } = function.dfg.insts[returned] else { return None; };
    let next = draft.publications.iter().find(|publication| publication.source == successor)?.resume_target;
    if destination.block(&function.dfg.value_lists) != next { return None; }
    let (_, result) = last_store(function, returned, params[0], 0)?;
    if !same(function, loaded(function, result, 0)?, child_x) { return None; }
    let (_, remaining) = last_store(function, returned, params[4], 0)?;
    if !same(function, loaded(function, remaining, 0)?, child_metadata) { return None; }
    let (_, remaining) = last_store(function, escaped, params[4], 0)?;
    if !same(function, loaded(function, remaining, 0)?, child_metadata) { return None; }
    let (reset, zero) = last_store(function, returned, receipt, offset_of!(MachineChildReceipt, entered))?;
    if constant(function, zero) != Some(0) || function.layout.prev_inst(returned) != Some(reset) { return None; }
    // Status must be the original child's actual result, without a renamed
    // parent Deopt or a synthetic success before the entered receipt settles.
    let scalar_status = function.layout.block_insts(block).find_map(|inst| match function.dfg.insts[inst] {
        InstructionData::Unary { opcode: Opcode::Uextend, arg } if same(function, arg, status) => function.dfg.inst_results(inst).first().copied(),
        _ => None,
    })?;
    let (_, stored_status) = last_store(function, terminal, receipt, offset_of!(MachineChildReceipt, status))?;
    if !same(function, stored_status, scalar_status) { return None; }
    Some(escaped)
}

pub(crate) fn verify_entry(function: &Function, identity: NativeFunctionIdentity) -> Option<VerifiedIntegerMachineChildClif> {
    if identity.role() != NativeFunctionRole::ExecutionWordIntegerEntry { return None; }
    let entry = function.layout.blocks().next()?;
    let params = function.dfg.block_params(entry);
    let mut calls = inventory(function);
    let (call, Opcode::Call) = calls.next()? else { return None; };
    if calls.next().is_some() || params.len() != 3 { return None; }
    let args = function.dfg.inst_args(call);
    if args.len() != 13 || !same(function, args[10], params[0]) || !same(function, args[11], params[1]) || !same(function, args[12], params[2]) { return None; }
    for (index, offset) in [offset_of!(FramePrefix, x), offset_of!(FramePrefix, y), offset_of!(FramePrefix, parents), offset_of!(FramePrefix, parent_capacity), offset_of!(FramePrefix, metadata), offset_of!(FramePrefix, reductions), offset_of!(FramePrefix, observed_interrupt)].into_iter().enumerate() {
        if !same(function, loaded(function, args[index], offset)?, params[2]) { return None; }
    }
    if !same(function, loaded(function, args[7], offset_of!(RuntimePrefix, interrupt))?, params[0])
        || !same(function, loaded(function, args[8], offset_of!(FramePrefix, resume))?, params[2])
        || !same(function, loaded(function, args[9], offset_of!(FramePrefix, parent_count))?, params[2])
    { return None; }
    Some(VerifiedIntegerMachineChildClif { identity, stencil: stencil_digest(function) })
}

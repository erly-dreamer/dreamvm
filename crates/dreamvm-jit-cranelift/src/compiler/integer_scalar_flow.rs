//! Two-scalar flow for the bounded integer body, not a general SSA verifier.
//!
//! Block-entry values are locators only. Every incoming branch argument must
//! carry the predecessor's derived current value. Only the existing semantic
//! debits, parent pushes/pops, canonical reloads and actual child return may
//! change that state. Physical metadata stores must publish that exact state.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
enum Event {
    Debit(u32),
    ExternalDebit,
    Push(Value),
    Pop(Value),
    Reload(usize),
    ChildReturn,
}

fn events(draft: &IntegerBodyDraft, child: Option<&ChildMemory>) -> Option<BTreeMap<Inst, Event>> {
    let function = &draft.context.func;
    let mut events = BTreeMap::new();
    let mut insert = |inst, event| {
        function.layout.inst_block(inst)?;
        events.insert(inst, event).is_none().then_some(())
    };
    let billed: Vec<_> = draft
        .execution
        .iter()
        .flat_map(|ir| ir.instructions())
        .filter(|node| {
            node.actions().iter().any(|action| {
                matches!(
                    action.kind,
                    ControlFlowEdgeKind::Return
                        | ControlFlowEdgeKind::CallReturn {
                            target: CallTarget::Local { .. }
                        }
                        | ControlFlowEdgeKind::TailTransfer {
                            target: CallTarget::Local { .. }
                        }
                )
            })
        })
        .map(|node| node.source)
        .collect();
    if billed.len() != draft.debits.len() {
        return None;
    }
    for source in billed {
        let debit = draft.debits.iter().find(|debit| debit.source == source)?;
        // The admitted local call and return actions share StandardCost's
        // one-reduction dispatch law. External debit remains target-owned.
        if debit.amount != dreamvm_interp::StandardCost::cost(&dreamvm_ir::Instruction::Return) {
            return None;
        }
        insert(debit.instruction, Event::Debit(debit.amount))?;
    }
    for parent in &draft.parents {
        let InstructionData::Store { args, .. } = function.dfg.insts[parent.term_store] else {
            return None;
        };
        let index = record_index(function, args[1])?;
        let cfg = ControlFlowGraph::with_function(function);
        let dom = DominatorTree::with_function(function, &cfg);
        if function.layout.inst_block(parent.count_update) != Some(parent.push_block)
            || !dom.dominates(
                parent.coordinate_store,
                parent.count_update,
                &function.layout,
            )
            || !dom.dominates(parent.term_store, parent.count_update, &function.layout)
        {
            return None;
        }
        insert(parent.count_update, Event::Push(index))?;
    }
    for parent in &draft.parent_restores {
        let InstructionData::Load { arg: address, .. } = function.dfg.insts[parent.term_load]
        else {
            return None;
        };
        let InstructionData::Jump { destination, .. } = function.dfg.insts[parent.dispatch_branch]
        else {
            return None;
        };
        let coordinate = *function.dfg.inst_results(parent.coordinate_load).first()?;
        // The explicit coordinate precedes any variable SSA arguments that
        // FunctionBuilder appends when sealing the shared return dispatcher.
        // The scalar edge verifier below qualifies those appended values.
        if !same(
            function,
            destination
                .args(&function.dfg.value_lists)
                .next()?
                .as_value()?,
            coordinate,
        ) {
            return None;
        }
        let cfg = ControlFlowGraph::with_function(function);
        let dom = DominatorTree::with_function(function, &cfg);
        if !dom.dominates(parent.term_load, parent.dispatch_branch, &function.layout)
            || !dom.dominates(
                parent.coordinate_load,
                parent.dispatch_branch,
                &function.layout,
            )
        {
            return None;
        }
        let index = record_index(function, address)?;
        let InstructionData::Binary {
            opcode: Opcode::Iadd,
            args,
        } = function.dfg.insts[definition(function, index)?]
        else {
            return None;
        };
        if constant(function, args[1]) != Some(u64::MAX) {
            return None;
        }
        let old_count = args[0];
        // The entry and every guarded push preserve count <= capacity.
        // Both actual pop reads must take this positive-count edge each time;
        // the transfer below separately joins old_count to the current SSA.
        let positive = function.layout.blocks().any(|block| {
            let Some(branch) = function.layout.last_inst(block) else {
                return false;
            };
            let InstructionData::Brif { arg, .. } = function.dfg.insts[branch] else {
                return false;
            };
            let Some(compare) = definition(function, arg) else {
                return false;
            };
            let InstructionData::IntCompare {
                opcode: Opcode::Icmp,
                cond: IntCC::NotEqual,
                args,
            } = function.dfg.insts[compare]
            else {
                return false;
            };
            same(function, args[0], old_count)
                && constant(function, args[1]) == Some(0)
                && [parent.term_load, parent.coordinate_load]
                    .into_iter()
                    .all(|load| parent_guard(function, &cfg, &dom, branch, load))
        });
        if !positive {
            return None;
        }
        let dispatch = function.layout.inst_block(parent.dispatch_branch)?;
        let saved = *function.dfg.inst_results(parent.term_load).first()?;
        let payload = function.layout.block_insts(dispatch).any(|inst| {
            matches!(function.dfg.insts[inst], InstructionData::Binary { opcode: Opcode::Sshr, args }
                if same(function, args[0], saved)
                    && constant(function, args[1]) == Some(u64::from(dreamvm_term::fixnum::TAG_SHIFT)))
        });
        if payload {
            // Runtime custody preserves this body's own parent prefix. Check
            // its actual stores encode Small words before admitting untagging.
            for pushed in &draft.parents {
                let word = function.dfg.inst_args(pushed.term_store)[0];
                let InstructionData::Binary {
                    opcode: Opcode::Bor,
                    args,
                } = function.dfg.insts[definition(function, word)?]
                else {
                    return None;
                };
                if constant(function, args[1]) != Some(dreamvm_term::fixnum::SMALL_TAG) {
                    return None;
                }
                let InstructionData::Binary {
                    opcode: Opcode::Ishl,
                    args,
                } = function.dfg.insts[definition(function, args[0])?]
                else {
                    return None;
                };
                if constant(function, args[1]) != Some(u64::from(dreamvm_term::fixnum::TAG_SHIFT)) {
                    return None;
                }
            }
        }
        insert(parent.dispatch_branch, Event::Pop(index))?;
    }
    for site in &draft.publications {
        insert(site.reload_reductions, Event::Reload(0))?;
        insert(site.reload_parent_count, Event::Reload(1))?;
    }
    if let Some(child) = child {
        insert(child.debit, Event::ExternalDebit)?;
        insert(child.returned_reductions, Event::ChildReturn)?;
    }
    #[cfg(feature = "repeated-pure-forwarding-jit")]
    for forwarding in &draft.forwardings {
        // The completed forwarding proof qualifies the source, guarded
        // constant debit and successor. Join its actual subtraction to the
        // same current-budget induction used by machine-child admission.
        let InstructionData::Binary {
            opcode: Opcode::Isub,
            args,
        } = function.dfg.insts[forwarding.debit]
        else {
            return None;
        };
        if !same(function, args[1], forwarding.debit_value) {
            return None;
        }
        insert(forwarding.debit, Event::ExternalDebit)?;
    }
    Some(events)
}

fn record_index(function: &Function, address: Value) -> Option<Value> {
    let InstructionData::Binary {
        opcode: Opcode::Iadd,
        args,
    } = function.dfg.insts[definition(function, address)?]
    else {
        return None;
    };
    let InstructionData::Binary {
        opcode: Opcode::Imul,
        args,
    } = function.dfg.insts[definition(function, args[1])?]
    else {
        return None;
    };
    Some(args[0])
}

pub(super) fn edge_value(
    function: &Function,
    value: Value,
    target: Block,
    edge: &cranelift_codegen::ir::BlockCall,
) -> Option<Value> {
    let value = function.dfg.resolve_aliases(value);
    match function.dfg.value_def(value) {
        ValueDef::Param(block, index) if block == target => {
            edge.args(&function.dfg.value_lists).nth(index)?.as_value()
        }
        _ => Some(value),
    }
}

/// Derive a block's current SSA values and the validity of its canonical
/// metadata slots. `published` means that slot equals the current value;
/// changing a scalar invalidates it until its exact value is stored again.
fn transfer(
    draft: &IntegerBodyDraft,
    params: &[Value],
    events: &BTreeMap<Inst, Event>,
    block: Block,
    mut published: [bool; 2],
    check_reload: bool,
) -> Option<([Value; 2], [bool; 2])> {
    let function = &draft.context.func;
    let mut current = *draft.scalar_entries.get(&block)?;
    let input_refusal = block == draft.refusal.block;
    for inst in function.layout.block_insts(block) {
        if let Some(event) = events.get(&inst) {
            match *event {
                Event::Debit(_) | Event::Push(_) => {
                    let (slot, increment) = match *event {
                        Event::Debit(amount) => (0, -i64::from(amount)),
                        Event::Push(index) => {
                            if !same(function, index, current[1]) {
                                return None;
                            }
                            (1, 1)
                        }
                        _ => return None,
                    };
                    let InstructionData::Binary {
                        opcode: Opcode::Iadd,
                        args,
                    } = function.dfg.insts[inst]
                    else {
                        return None;
                    };
                    if !same(function, args[0], current[slot])
                        || constant(function, args[1]) != Some(increment as u64)
                    {
                        return None;
                    }
                    current[slot] = *function.dfg.inst_results(inst).first()?;
                    published[slot] = false;
                }
                Event::ExternalDebit => {
                    let InstructionData::Binary {
                        opcode: Opcode::Isub,
                        args,
                    } = function.dfg.insts[inst]
                    else {
                        return None;
                    };
                    if !same(function, args[0], current[0]) {
                        return None;
                    }
                    current[0] = *function.dfg.inst_results(inst).first()?;
                    published[0] = false;
                }
                Event::Pop(value) => {
                    let InstructionData::Binary {
                        opcode: Opcode::Iadd,
                        args,
                    } = function.dfg.insts[definition(function, value)?]
                    else {
                        return None;
                    };
                    if !same(function, args[0], current[1])
                        || constant(function, args[1]) != Some(u64::MAX)
                    {
                        return None;
                    }
                    current[1] = value;
                    published[1] = false;
                }
                Event::Reload(slot) => {
                    let value = *function.dfg.inst_results(inst).first()?;
                    let offset = if slot == 0 { 0 } else { 24 };
                    if !same(function, loaded(function, value, offset)?, params[4])
                        || (check_reload && !published[slot])
                    {
                        return None;
                    }
                    current[slot] = value;
                }
                Event::ChildReturn => {
                    current[0] = *function.dfg.inst_results(inst).first()?;
                    published[0] = false;
                }
            }
        }
        if let InstructionData::Store { args, offset, .. } = function.dfg.insts[inst]
            && same(function, args[1], params[4])
            && !input_refusal
        {
            let slot = match i32::from(offset) {
                0 => Some(0),
                24 => Some(1),
                _ => None,
            };
            if let Some(slot) = slot {
                if !same(function, args[0], current[slot]) {
                    return None;
                }
                published[slot] = true;
            }
        }
    }
    Some((current, published))
}

pub(super) fn verify(
    draft: &IntegerBodyDraft,
    params: &[Value],
    child: Option<&ChildMemory>,
) -> Option<BTreeSet<Inst>> {
    let function = &draft.context.func;
    let entry = function.layout.blocks().next()?;
    if draft.scalar_entries.len() != function.layout.blocks().count()
        || !same(function, draft.scalar_entries.get(&entry)?[0], params[5])
        || !same(function, draft.scalar_entries.get(&entry)?[1], params[9])
    {
        return None;
    }
    let events = events(draft, child)?;
    let mut outputs = BTreeMap::new();
    for block in function.layout.blocks() {
        let (current, _) = transfer(draft, params, &events, block, [true; 2], false)?;
        outputs.insert(block, current);
    }
    let cfg = ControlFlowGraph::with_function(function);
    if cfg.pred_iter(entry).next().is_some() {
        return None;
    }
    for block in function.layout.blocks() {
        let terminal = function.layout.last_inst(block)?;
        for edge in function.dfg.insts[terminal]
            .branch_destination(&function.dfg.jump_tables, &function.dfg.exception_tables)
        {
            let target = edge.block(&function.dfg.value_lists);
            let expected = draft.scalar_entries.get(&target)?;
            for slot in 0..2 {
                if !same(
                    function,
                    edge_value(function, expected[slot], target, edge)?,
                    outputs[&block][slot],
                ) {
                    return None;
                }
            }
        }
    }
    // Greatest fixed point for the two metadata-valid bits. Debit/pop/push
    // invalidate; exact stores restore. A reload must be valid on every path.
    let mut published: BTreeMap<_, _> = function
        .layout
        .blocks()
        .map(|block| (block, [true; 2]))
        .collect();
    loop {
        let mut changed = false;
        for block in function.layout.blocks() {
            let incoming = cfg.pred_iter(block).fold([true; 2], |valid, pred| {
                std::array::from_fn(|slot| valid[slot] && published[&pred.block][slot])
            });
            let (_, outgoing) = transfer(draft, params, &events, block, incoming, false)?;
            if published[&block] != outgoing {
                published.insert(block, outgoing);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for block in function.layout.blocks() {
        let incoming = cfg.pred_iter(block).fold([true; 2], |valid, pred| {
            std::array::from_fn(|slot| valid[slot] && published[&pred.block][slot])
        });
        transfer(draft, params, &events, block, incoming, true)?;
    }
    // These accesses use current_count - 1 under current_count != 0. Exact
    // SSA transitions and metadata validity above close the induction; the
    // memory consumer still qualifies entry domination and every guarded
    // push, as well as the actual address, width and record offsets.
    Some(
        draft
            .parent_restores
            .iter()
            .flat_map(|parent| [parent.term_load, parent.coordinate_load])
            .collect(),
    )
}

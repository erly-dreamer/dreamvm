//! Recursion-mode (non-tail self-recursion) SCC discovery and admission.

use super::*;

// ---------------------------------------------------------------------------
// Recursion mode (Shape-1 non-tail self-recursion) admission
// ---------------------------------------------------------------------------

/// A validated member of a recursion SCC: its IR plus the per-instruction
/// Y-depth (spill lengths) that recursion admission produced for it.
pub(super) struct SccMember {
    pub(super) func_ir: FunctionIr,
    pub(super) y_depth: Vec<usize>,
    pub(super) cache_guarded_x_operands: bool,
}

/// Maximum SCC size admitted to recursion mode. Real mutual recursion is 2-3
/// functions; a giant SCC (unlikely, and expensive to batch-compile) stays
/// interpreted.
pub(super) const RECURSION_SCC_MAX: usize = 8;

/// Select the emitter that consumes the shared SCC and frame-depth facts.
/// The historical object emitter has no external-call context for a member.
/// The integer body instead seals each member's actual call handoff.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RecursionAdmission {
    Legacy,
    IntegerBody,
}

/// Recursion-mode admission, unified across increment 1 (self-recursion),
/// increment 2 (mutual recursion), and tail-call cycles (mutual/cyclic TAIL
/// recursion). If the head participates in a closed local recursion SCC -- a
/// set `S` of same-module functions reachable from the head over NON-tail `Call`
/// and/or TAIL `CallOnly` edges, closed under those edges, `|S| <=
/// RECURSION_SCC_MAX`, with the head ON an admitted cycle -- return the ordered
/// members (head first), each admitted (`recursion_admit`) and Y-depth-analysed.
/// Otherwise `None` (the caller runs the non-recursion inline/native/leaf path).
/// A depth-1 self-`Call` is the `|S|=1` case -- ONE code path, no self-only
/// special-casing.
///
/// Requiring the head to be on a cycle is what keeps a plain acyclic helper call
/// (`h -> g`, `g` a leaf) OUT of recursion mode: that is better served by the
/// inline/native path, which need not pay the burst/unwind machinery.
///
/// CYCLE ADMISSION (the tail-call-cycle increment). Two cycle shapes admit:
///   * a NON-TAIL cycle: any `Call` edge back to the head (a self-`Call` is the
///     length-1 case; a partner `Call` is mutual non-tail recursion), or
///   * a MULTI-FUNCTION TAIL cycle: a `CallOnly` edge back to the head from a
///     DIFFERENT member (e.g. `p` tail-calls `q`, `q` tail-calls `p`).
///
/// A pure SELF-tail loop (the head tail-calling ITSELF, `|S|==1`) is NOT
/// admitted here: it is the S3b native reduction-yielding loop (lowered as a
/// tight backedge in `compile_one`), not the burst/unwind recursion path. The
/// self-tail edge sets neither flag below, so a head whose only cycle is a
/// self-`CallOnly` falls through to `compile_one`'s S3b handling. A self-`Call`
/// (non-tail) DOES admit (increment 1); a head mixing a self-`Call` with a
/// self-`CallOnly` admits via the `Call` edge and the `CallOnly` lowers as a
/// recursion-mode member tail call (correct, just not the tightest loop).
/// Within the forward-reachable set `order` (built by `recursion_scc`'s BFS from
/// the head), return the entry labels of the functions from which `head_label`
/// is reachable BACK over local `Call`/`CallOnly` edges. Intersected with `order`
/// this is the head's strongly-connected component -- the members mutually
/// recursive with the head. Any cycle through the head stays inside `order`, so
/// reverse edges are computed over `order` alone.
fn scc_members_reaching_head(
    head_label: u32,
    order: &[&FunctionIr],
    module: &DreamModule,
) -> HashSet<u32> {
    let in_order: HashSet<u32> = order.iter().map(|f| f.entry.0).collect();
    // reverse[callee] = callers of `callee` that are themselves in `order`.
    let mut reverse: HashMap<u32, Vec<u32>> = HashMap::new();
    for f in order {
        let (s, e) = function_instruction_range(module, f);
        for instr in &module.instructions[s..e] {
            let tgt = match instr {
                Instruction::Call { label, .. } | Instruction::CallOnly { label, .. } => label.0,
                _ => continue,
            };
            if in_order.contains(&tgt) {
                reverse.entry(tgt).or_default().push(f.entry.0);
            }
        }
    }
    let mut reached: HashSet<u32> = HashSet::new();
    reached.insert(head_label);
    let mut stack = vec![head_label];
    while let Some(n) = stack.pop() {
        if let Some(preds) = reverse.get(&n) {
            for &p in preds {
                if reached.insert(p) {
                    stack.push(p);
                }
            }
        }
    }
    reached
}

/// Emit the actual initial integer recursion body through the shared fused
/// selection and source-coordinate recipes. This remains an unpublished
/// compiler draft until its full statepoint and runtime authorities join.
#[allow(dead_code)]
pub(crate) fn lower_execution_word_integer_body(
    module: &DreamModule,
    head: &FunctionIr,
    bif_table: &BifTable,
    call_conv: CallConv,
) -> Result<
    crate::execution_word_lowering::IntegerBodyDraft,
    crate::execution_word_lowering::RecursiveCallPublicationError,
> {
    use crate::execution_word_lowering::{RecursiveCallPublicationError, lower_integer_body};
    if !(1..=2).contains(&head.arity) {
        return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
    }
    if let Some(members) =
        recursion_scc_for(module, head, bif_table, RecursionAdmission::IntegerBody)
        && let Some(selected) = members
            .iter()
            .position(|member| member.func_ir.entry == head.entry)
    {
        let fused = if fused_non_tail_scc_admitted(module, &members)
            && fused_non_tail_typed_hot_admitted_for(
                module,
                &members,
                bif_table,
                RecursionAdmission::IntegerBody,
            ) {
            Some(fused_non_tail_entry_body_inputs(module, &members, selected))
        } else if fused_tail_cycle_admitted(module, &members) {
            Some(fused_tail_body_inputs(module, &members, selected))
        } else {
            None
        };
        if let Some((instructions, sources, _)) = fused {
            let entries: Vec<_> = members.iter().map(|member| member.func_ir.entry).collect();
            return lower_integer_body(
                module,
                head,
                &entries,
                &instructions,
                &sources,
                bif_table,
                call_conv,
            );
        }
    }
    let (entries, instructions, sources) = closed_integer_body_inputs(module, head)?;
    lower_integer_body(
        module,
        head,
        &entries,
        &instructions,
        &sources,
        bif_table,
        call_conv,
    )
}

type IntegerBodyInputs = (Vec<Label>, Vec<Instruction>, Vec<usize>);

fn closed_integer_body_inputs(
    module: &DreamModule,
    head: &FunctionIr,
) -> Result<IntegerBodyInputs, crate::execution_word_lowering::RecursiveCallPublicationError> {
    use crate::execution_word_lowering::RecursiveCallPublicationError;
    let facts = module
        .analyze_function(head)
        .map_err(|_| RecursiveCallPublicationError::Semantic)?;
    let execution = facts.compiler_execution_ir();
    let mut has_non_self_tail_local_call = false;
    let mut head_returns = false;
    for node in execution.instructions() {
        if !matches!(
            &node.reachability,
            dreamvm_ir::InstructionReachability::Reachable(_)
        ) {
            continue;
        }
        let instruction = module
            .instructions
            .get(node.source.offset.index())
            .ok_or(RecursiveCallPublicationError::Semantic)?;
        match instruction {
            Instruction::CallOnly { label, arity }
                if *label == head.entry && *arity == head.arity => {}
            Instruction::Call { .. } | Instruction::CallOnly { .. } => {
                has_non_self_tail_local_call = true;
            }
            Instruction::Return | Instruction::CallExtOnly { .. } => head_returns = true,
            _ => {}
        }
    }
    if !has_non_self_tail_local_call {
        if !head_returns {
            return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
        }
        let (start, end) = function_instruction_range(module, head);
        let mut instructions = Vec::new();
        instructions
            .try_reserve_exact(end - start)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        instructions.extend(module.instructions[start..end].iter().cloned());
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(end - start)
            .map_err(|_| RecursiveCallPublicationError::Storage)?;
        sources.extend(start..end);
        return Ok((vec![head.entry], instructions, sources));
    }

    // Closed multi-member integer group: admit forward-reachable local helpers
    // (such as `id/1` inside `rm(N, Acc) -> rm(N - 1, id(N))`) only when `head`
    // itself lies on a genuine recursion/tail cycle. Acyclic entry wrappers
    // whose tail call merely hands off into a separate cycle (`jit_tailchain:run/1`)
    // have no incoming cycle edge to `head` and remain `NotRecursion`.
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();
    let mut in_set: HashSet<u32> = HashSet::new();
    in_set.insert(head.entry.0);
    let mut order: Vec<&FunctionIr> = vec![head];
    let mut queue: std::collections::VecDeque<&FunctionIr> = std::collections::VecDeque::new();
    queue.push_back(head);
    let mut head_has_cycle_edge = false;
    let mut any_returns = false;

    while let Some(f) = queue.pop_front() {
        let member_facts = module
            .analyze_function(f)
            .map_err(|_| RecursiveCallPublicationError::Semantic)?;
        let member_exec = member_facts.compiler_execution_ir();
        for node in member_exec.instructions() {
            if !matches!(
                &node.reachability,
                dreamvm_ir::InstructionReachability::Reachable(_)
            ) {
                continue;
            }
            let instr = module
                .instructions
                .get(node.source.offset.index())
                .ok_or(RecursiveCallPublicationError::Semantic)?;
            match instr {
                Instruction::Call { label, arity } | Instruction::CallOnly { label, arity } => {
                    let callee = label_map
                        .get(&label.0)
                        .copied()
                        .ok_or(RecursiveCallPublicationError::NotRecursion)?;
                    if callee.arity != *arity || !(1..=2).contains(&callee.arity) {
                        return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
                    }
                    if label.0 == head.entry.0 {
                        head_has_cycle_edge = true;
                    }
                    if in_set.insert(label.0) {
                        if in_set.len() > RECURSION_SCC_MAX {
                            return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
                        }
                        order.push(callee);
                        queue.push_back(callee);
                    }
                }
                Instruction::Return | Instruction::CallExtOnly { .. } => {
                    any_returns = true;
                }
                _ => {}
            }
        }
    }

    if !head_has_cycle_edge {
        return Err(RecursiveCallPublicationError::NotRecursion);
    }
    if !any_returns {
        return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
    }

    // Reject a `head` tail-escape (`CallOnly`) to a function that cannot return
    // to `head` when `parent_count == 0` unless `head` itself is on a cycle;
    // even on a cycle, keep `CallOnly` from cycle members inside `reaches_head`
    // unless called beneath a non-tail `Call` helper. Checking that any
    // `CallOnly` from `reaches_head` stays in `reaches_head` preserves exact
    // tail-cycle closure while letting one-way non-tail `Call` helpers `Return`.
    let reaches_head = scc_members_reaching_head(head.entry.0, &order, module);
    for f in &order {
        let (s, e) = function_instruction_range(module, f);
        if reaches_head.contains(&f.entry.0) {
            for instr in &module.instructions[s..e] {
                if let Instruction::CallOnly { label, .. } = instr
                    && !reaches_head.contains(&label.0)
                {
                    return Err(RecursiveCallPublicationError::NotRecursion);
                }
            }
        } else {
            // Keep one-way local helpers closed inside the module so every
            // helper return stays strictly in-register without external exits.
            for instr in &module.instructions[s..e] {
                if matches!(
                    instr,
                    Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
                ) {
                    return Err(RecursiveCallPublicationError::UnsupportedIntegerBody);
                }
            }
        }
    }

    let total_len: usize = order
        .iter()
        .map(|f| {
            let (s, e) = function_instruction_range(module, f);
            e - s
        })
        .sum();
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(order.len())
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    let mut instructions = Vec::new();
    instructions
        .try_reserve_exact(total_len)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(total_len)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for f in order {
        entries.push(f.entry);
        let (s, e) = function_instruction_range(module, f);
        instructions.extend(module.instructions[s..e].iter().cloned());
        sources.extend(s..e);
    }
    Ok((entries, instructions, sources))
}

pub(super) fn recursion_scc(
    module: &DreamModule,
    head: &FunctionIr,
    bif_table: &BifTable,
) -> Option<Vec<SccMember>> {
    recursion_scc_for(module, head, bif_table, RecursionAdmission::Legacy)
}

fn recursion_scc_for(
    module: &DreamModule,
    head: &FunctionIr,
    bif_table: &BifTable,
    admission: RecursionAdmission,
) -> Option<Vec<SccMember>> {
    let label_map: HashMap<u32, &FunctionIr> =
        module.functions.iter().map(|f| (f.entry.0, f)).collect();

    // BFS the local call graph over NON-tail `Call` AND tail `CallOnly` edges
    // from the head. `order` is discovery order (head first); `in_set` dedups by
    // entry label. A `Call`/`CallOnly` target that does not resolve to a local
    // function, or whose arity disagrees with the resolved function, is malformed
    // for a clean SCC -> bail (the non-recursion path handles it).
    // `head_on_cycle_call` is set by any `Call` edge back to the head (self or
    // mutual non-tail recursion). `head_on_tail_cycle_multi` is set by a
    // `CallOnly` edge back to the head from a DIFFERENT member (a multi-function
    // tail cycle); a self-tail edge sets NEITHER (S3b owns it).
    let mut in_set: HashSet<u32> = HashSet::new();
    in_set.insert(head.entry.0);
    let mut order: Vec<&FunctionIr> = vec![head];
    let mut queue: std::collections::VecDeque<&FunctionIr> = std::collections::VecDeque::new();
    queue.push_back(head);
    let mut head_on_cycle_call = false;
    let mut head_on_tail_cycle_multi = false;

    while let Some(f) = queue.pop_front() {
        let (s, e) = function_instruction_range(module, f);
        for instr in &module.instructions[s..e] {
            let (label, arity, is_tail) = match instr {
                Instruction::Call { label, arity } => (label, arity, false),
                Instruction::CallOnly { label, arity } => (label, arity, true),
                _ => continue,
            };
            let callee = label_map.get(&label.0)?;
            if callee.arity != *arity {
                return None;
            }
            if label.0 == head.entry.0 {
                if is_tail {
                    // A self-tail edge (head -> head via CallOnly) is S3b's
                    // territory; only a DIFFERENT member's tail edge to the head
                    // opens an admitted multi-function tail cycle.
                    if f.entry.0 != head.entry.0 {
                        head_on_tail_cycle_multi = true;
                    }
                } else {
                    head_on_cycle_call = true;
                }
            }
            if in_set.insert(label.0) {
                if in_set.len() > RECURSION_SCC_MAX {
                    return None;
                }
                order.push(callee);
                queue.push_back(callee);
            }
        }
    }

    if !(head_on_cycle_call || head_on_tail_cycle_multi) {
        return None;
    }

    // Restrict `order` (everything forward-reachable from the head) to the head's
    // TRUE SCC: keep only functions from which the head is reachable BACK, i.e.
    // mutually recursive with it. A one-way callee -- e.g. sieve's
    // list-comprehension helper `-sieve/1-lc$^0/1-0-/2`, which sieve calls but
    // which never calls sieve -- is NOT a recursion member; it lowers as a
    // non-member native call-out (planned in `compile_scc`). Without this,
    // a one-way callee's own opcodes (the helper's cold `call_ext_only
    // erlang:error/1`) would reject the whole SCC. The head is trivially in its
    // own SCC; a pure self-recursion stays the singleton, mutual recursion keeps
    // both partners.
    let reaches_head = scc_members_reaching_head(head.entry.0, &order, module);
    let order: Vec<&FunctionIr> = order
        .into_iter()
        .filter(|f| reaches_head.contains(&f.entry.0))
        .collect();

    // The member `(entry-label, arity)` set, for per-member call-target checks.
    // Both `Call` and `CallOnly` targets are members; `recursion_admit` admits a
    // member `CallOnly` (tail call) as well as a member `Call` (non-tail).
    let members: HashSet<(u32, u32)> = order.iter().map(|f| (f.entry.0, f.arity)).collect();

    let cache_guarded_x_operands = head_on_tail_cycle_multi;

    // Admit every member (Tier set + verified Y-depth). Any rejection fails the
    // WHOLE SCC (sound: the interpreter is always a correct executor).
    let mut result = Vec::with_capacity(order.len());
    for f in order {
        let (s, e) = function_instruction_range(module, f);
        let y_depth = recursion_admit_for(
            module,
            &module.instructions[s..e],
            &members,
            bif_table,
            admission,
        )
        .ok()?;
        result.push(SccMember {
            func_ir: (*f).clone(),
            y_depth,
            cache_guarded_x_operands,
        });
    }
    Some(result)
}

/// The in-slice label targets an instruction may branch to (fail labels + select
/// cases), for the recursion-mode Y-depth join verification. Deopt-only ops
/// (`get_tuple_element`, `put_map_*`, ...) branch to the shadow unwind block, not
/// an in-slice label, so they contribute no target here. `NO_FAIL` (label 0) is
/// filtered by the caller.
pub(super) fn branch_target_labels(instr: &Instruction) -> Vec<u32> {
    match instr {
        Instruction::GcBif2 { fail, .. }
        | Instruction::Bif2 { fail, .. }
        | Instruction::GcBif1 { fail, .. }
        | Instruction::Bif1 { fail, .. }
        | Instruction::IsEqExact { fail, .. }
        | Instruction::IsGe { fail, .. }
        | Instruction::IsLt { fail, .. }
        | Instruction::IsInteger { fail, .. }
        | Instruction::IsAtom { fail, .. }
        | Instruction::IsPid { fail, .. }
        | Instruction::IsList { fail, .. }
        | Instruction::IsNil { fail, .. }
        | Instruction::IsNonemptyList { fail, .. }
        | Instruction::IsTuple { fail, .. }
        | Instruction::IsMap { fail, .. }
        | Instruction::IsFloat { fail, .. }
        | Instruction::IsNumber { fail, .. }
        | Instruction::IsBinary { fail, .. }
        | Instruction::IsReference { fail, .. }
        | Instruction::IsPort { fail, .. }
        | Instruction::IsFunction { fail, .. }
        | Instruction::IsBoolean { fail, .. }
        | Instruction::IsBitstring { fail, .. }
        | Instruction::IsFunction2 { fail, .. }
        | Instruction::TestArity { fail, .. }
        | Instruction::IsTaggedTuple { fail, .. }
        | Instruction::HasMapFields { fail, .. }
        | Instruction::GetMapElements { fail, .. }
        | Instruction::IsAnyNativeRecord { fail, .. }
        | Instruction::IsNativeRecord { fail, .. }
        | Instruction::GetRecordElements { fail, .. }
        | Instruction::IsRecordAccessible { fail, .. }
        | Instruction::GetRecordField { fail, .. }
        | Instruction::BsMatch { fail, .. }
        | Instruction::BsGetBinary2 { fail, .. } => vec![fail.0],
        Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(fail),
            ..
        }
        | Instruction::BsStartMatch4 {
            mode: BsStartMode::Branch(fail),
            ..
        } => vec![fail.0],
        Instruction::SelectVal { fail, cases, .. } => {
            let mut v: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
            v.push(fail.0);
            v
        }
        Instruction::SelectTupleArity { fail, cases, .. } => {
            let mut v: Vec<u32> = cases.iter().map(|(_, l)| l.0).collect();
            v.push(fail.0);
            v
        }
        _ => Vec::new(),
    }
}

/// True if `instr`'s recursion-mode codegen TERMINATES the current basic block
/// (so the textual fall-through is unreachable). Mirrors what `emit_instrs`
/// emits: `Return` returns, `select_*` and the native-record guards jump away,
/// `func_info` unwinds. (`func_info` never appears in a head slice -- the slice
/// ends before the next function's prologue -- but is handled for safety.)
fn recursion_terminates_block(module: &DreamModule, instr: &Instruction) -> bool {
    // W3b: a never-returning erlang:error/1 / nif_error/1 call-out jumps to the
    // unwind block and never falls through, so the textual fall-through is
    // unreachable (like `raise`). Marking it a terminator keeps the depth-join
    // check from spuriously rejecting the (dead) code after a base-clause error
    // tail.
    if is_never_returning_error_call(module, instr) {
        return true;
    }
    matches!(
        instr,
        Instruction::Return
            | Instruction::FuncInfo { .. }
            | Instruction::SelectVal { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
    )
}

/// Compute the pre-instruction Y-frame depth for an acyclic leaf/inlining
/// body. Heap-reservation unwinds need this per-activation length because every
/// inlined function shares one native Y-stack. Treating the total native stack
/// length as the current frame would merge callers and callees into one BEAM
/// activation when the interpreter reconstructs the call stack.
pub(super) fn leaf_y_depth(
    module: &DreamModule,
    instrs: &[Instruction],
) -> Result<Vec<usize>, &'static str> {
    let mut depth = vec![0usize; instrs.len()];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open = 0usize;
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            match label_depth.get(n) {
                Some(&expected) => {
                    if reachable && y_open != expected {
                        return Err("leaf-y-depth-join");
                    }
                    y_open = expected;
                }
                None => {
                    label_depth.insert(*n, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;
        match instr {
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            _ => {}
        }

        for target in branch_target_labels(instr) {
            if target == 0 {
                continue;
            }
            match label_depth.get(&target) {
                Some(&expected) if expected != y_open => {
                    return Err("leaf-y-depth-branch");
                }
                Some(_) => {}
                None => {
                    label_depth.insert(target, y_open);
                }
            }
        }

        reachable = !recursion_terminates_block(module, instr);
    }

    Ok(depth)
}

/// Admit ONE recursion-SCC member and produce its per-instruction PRE-execution
/// Y-depth (the number of live Y slots), used as the compile-time spill length
/// at every unwind site. `members` is the `(entry-label, arity)` set of the whole
/// SCC (a self-recursion is the singleton case). Rejects (falling the whole SCC
/// back to the interpreter, which is always sound) if: a `Call` targets a
/// non-member; a `CallOnly` targets a non-member, or has a non-empty live Y frame
/// at the call (a defensive fence -- valid BEAM tail calls always clean their
/// frame); a `Trim` appears (its Y-depth effect is not modelled by the JIT's
/// no-op lowering); any op outside the Tier-1/Tier-2 support set appears; or the
/// Y-depth cannot be statically verified consistent at a control-flow join. A
/// `CallOnly` to a fellow member IS admitted (the tail-call-cycle increment): it
/// lowers as a budget-checked native tail call that unwinds on budget exhaustion
/// (spill length 0 at the call site -- the Y frame is empty there).
pub(super) fn recursion_admit(
    module: &DreamModule,
    instrs: &[Instruction],
    members: &HashSet<(u32, u32)>,
    bif_table: &BifTable,
) -> Result<Vec<usize>, &'static str> {
    recursion_admit_for(
        module,
        instrs,
        members,
        bif_table,
        RecursionAdmission::Legacy,
    )
}

fn recursion_admit_for(
    module: &DreamModule,
    instrs: &[Instruction],
    members: &HashSet<(u32, u32)>,
    bif_table: &BifTable,
    admission: RecursionAdmission,
) -> Result<Vec<usize>, &'static str> {
    let n = instrs.len();
    let mut depth = vec![0usize; n];
    let mut label_depth: HashMap<u32, usize> = HashMap::new();
    let mut y_open: usize = 0;
    // Whether the current point is reachable by fall-through (false right after a
    // block terminator, until the next label re-establishes reachability).
    let mut reachable = true;

    for (idx, instr) in instrs.iter().enumerate() {
        if let Instruction::Label { n: ln } = instr {
            // Adopt (or verify) the depth established by branches into this label.
            match label_depth.get(ln) {
                Some(&d) => {
                    if reachable && y_open != d {
                        return Err("recursion-y-depth-join");
                    }
                    y_open = d;
                }
                None => {
                    label_depth.insert(*ln, y_open);
                }
            }
            depth[idx] = y_open;
            reachable = true;
            continue;
        }

        depth[idx] = y_open;

        match instr {
            Instruction::Call { .. } => {
                // A `Call` to a fellow SCC member lowers as a native member call
                // / fused CPS push. A NON-member `Call` (e.g. sieve's
                // list-comprehension helper) lowers as a native single-shot
                // call-out, provided `compile_scc` can plan the callee to a
                // single-shot native function; if it cannot, the whole SCC falls
                // back to the interpreter via the leaf path (see
                // `plan_recursion_call_outs`). Neither changes the Y-frame depth,
                // so admission does not distinguish them here.
            }
            Instruction::CallOnly { label, arity } => {
                // A tail call to a fellow SCC member lowers as a recursion-mode
                // native tail call (budget-checked, unwind-propagating). A tail
                // call to a NON-member rejects the whole SCC.
                if !members.contains(&(label.0, *arity)) {
                    return Err("recursion-call-only-nonmember");
                }
                // Defensive fence mirroring the S3b self-tail invariant: a
                // `CallOnly` in valid BEAM always has an empty live Y frame
                // (`call_only` has no frame, or `call_last N L D` lowers to
                // `Deallocate(N) + CallOnly`, driving `y_open` to 0 first). The
                // spill length at a tail-call unwind site is this instruction's
                // `y_depth` (= `y_open`); a non-zero value would lose the frame
                // on a mid-cycle yield, so reject defensively (the interpreter
                // is always a correct executor).
                if y_open != 0 {
                    return Err("recursion-call-only-y-open");
                }
            }
            Instruction::CallExt { .. } if admission == RecursionAdmission::IntegerBody => {
                // This leaves frame depth unchanged. The integer lowerer and
                // sealed statepoints validate the actual arguments, frame,
                // handler state and successor before publishing the product.
            }
            Instruction::Trim { .. } => return Err("recursion-trim"),
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                y_open += *stack_need as usize;
            }
            Instruction::Deallocate { n } => {
                y_open = y_open.saturating_sub(*n as usize);
            }
            other => {
                if let Some(name) = unsupported_name(module, other, bif_table) {
                    return Err(name);
                }
                for tgt in branch_target_labels(other) {
                    if tgt == 0 {
                        continue;
                    }
                    match label_depth.get(&tgt) {
                        Some(&d) => {
                            if d != y_open {
                                return Err("recursion-y-depth-branch");
                            }
                        }
                        None => {
                            label_depth.insert(tgt, y_open);
                        }
                    }
                }
            }
        }

        reachable = !recursion_terminates_block(module, instr);
    }

    Ok(depth)
}

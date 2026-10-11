//! Exact source plan for the private whole counters:add loop product.
//!
//! This plan admits one complete function shape by its semantic bytecode and
//! CFG. It retains no runtime term, owner, root, epoch, or execution authority.

use dreamvm_ir::{
    CompilerExecutionIr, DreamModule, FrameState, FunctionIr, Instruction, InstructionReachability,
    InstructionSource, Label, ModuleValue, Operand, Register,
};
use sha2::{Digest, Sha256};
use thiserror::Error;

const MAX_COUNTER_LOOP_SOURCE_SITES: usize = 64;

/// Semantic role of one exact source instruction in the selected loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterLoopRole {
    /// No-effect label or line marker retained for exact source accounting.
    Marker,
    /// Entry `K =:= 0` branch selecting the base case or loop body.
    EntryGuard,
    /// Base-case `ok` result move.
    BaseCaseResult,
    /// Base-case canonical return.
    BaseCaseReturn,
    /// Original two-slot frame allocation.
    Allocate,
    /// Save the small loop counter in Y0.
    SaveCounter,
    /// Save the canonical reference in Y1.
    SaveReference,
    /// Set the counters index argument to one.
    SetIndex,
    /// Set the counters delta argument to one.
    SetDelta,
    /// The one canonical external counters:add/3 call site.
    CallExt,
    /// The source decrement by one, proved to be `erlang:-/2` by its BIF key.
    Decrement,
    /// Restore the reference from Y1 to X0.
    RestoreReference,
    /// Close the two-slot source-atomic tail-call frame.
    Deallocate,
    /// Same-function tail-call backedge to the complete entry path.
    CallOnly,
}

/// One reachable original instruction and its exact stop metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterLoopSite {
    /// Exact instruction source in the original function.
    pub source: InstructionSource,
    /// Source-derived semantic role.
    pub role: CounterLoopRole,
    /// Logical frame shape before the original instruction.
    pub frame: FrameState,
    /// Logical frame shape after its successful source effect.
    pub frame_after: FrameState,
    /// Original source opcode reduction debit.
    pub opcode_debit: u32,
    /// Poll budget, step cap, young pressure, and code epoch before this source.
    pub poll_before_operation: bool,
    /// Live X prefix installed if this source opcode begins execution.
    pub executes_gc_live_hint: Option<u16>,
    /// Plan-local GC hint before this source, if a prior source in the closed
    /// straight-line body set one. `None` means preserve the incoming process
    /// hint. At the entry join that preserves either the caller's initial hint
    /// or the zero written by GcBif2 across the same-entry backedge.
    pub gc_live_hint_before: Option<u16>,
}

/// Owned, source-bound plan for one complete two-argument counter loop.
pub struct CounterLoopPlan {
    execution: CompilerExecutionIr,
    sites: Vec<CounterLoopSite>,
    entry: u32,
    fingerprint: [u8; 32],
}

impl CounterLoopPlan {
    /// Exact semantic IR retained after the compiler context is released.
    pub fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }

    /// Reachable original sites in canonical source order.
    pub fn sites(&self) -> &[CounterLoopSite] {
        &self.sites
    }

    /// Ordinal of the function's original entry label in `sites`.
    pub fn entry(&self) -> u32 {
        self.entry
    }

    /// Exact source site for one unique semantic role.
    pub fn site(&self, role: CounterLoopRole) -> Option<&CounterLoopSite> {
        self.sites.iter().find(|site| site.role == role)
    }

    /// Canonical semantic, role, frame, debit, and GC-hint commitment.
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    /// Requested retained heap payload, including spare site capacity.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        let sites = self
            .sites
            .capacity()
            .checked_mul(core::mem::size_of::<CounterLoopSite>())?;
        u64::try_from(sites).ok()?.checked_add(
            crate::integer_recursion_before_instruction::execution_retained_heap_bytes(
                &self.execution,
            )?,
        )
    }
}

/// Typed refusal for a function outside the exact bounded loop source shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CounterLoopRejection {
    /// The module, function, source, or semantic CFG is inconsistent.
    #[error("counter-loop source or CFG is inconsistent")]
    Semantic,
    /// A reachable instruction or frame shape is outside this experiment.
    #[error("counter-loop instruction or frame shape is unsupported")]
    Unsupported,
    /// Bounded source-plan storage cannot be admitted.
    #[error("counter-loop plan storage admission failed")]
    Storage,
}

/// Bind and validate the maintained two-argument counter-loop source shape.
///
/// `subtract_bif` must be the canonical runtime-table identity for
/// `erlang:-/2`; the backend supplies that identity and independently checks
/// its symbol before emitting scalar arithmetic. The exact source plan then
/// binds that identity to the original GcBif2 operand and destination.
///
/// The matcher intentionally ignores module and function names. It admits a
/// complete function only when its entry guard, base return, source-atomic
/// two-slot frame, canonical counters:add/3 call, decrement, and same-entry
/// tail call form this exact semantic CFG.
///
/// # Errors
/// Returns a typed refusal when source facts, instruction shape, CFG, frames,
/// or plan storage do not satisfy this bounded shape.
pub fn prepare_counter_loop_plan(
    module: &DreamModule,
    function: &FunctionIr,
    subtract_bif: dreamvm_term::BifRef,
) -> Result<CounterLoopPlan, CounterLoopRejection> {
    if function.arity != 2 {
        return Err(CounterLoopRejection::Unsupported);
    }
    let facts = module
        .analyze_function(function)
        .map_err(|_| CounterLoopRejection::Semantic)?;
    let execution = facts.compiler_execution_ir();
    if execution.instructions().len() > MAX_COUNTER_LOOP_SOURCE_SITES {
        return Err(CounterLoopRejection::Unsupported);
    }
    let binding = execution
        .bind(module)
        .map_err(|_| CounterLoopRejection::Semantic)?;
    let entry_ip = *module
        .label_offsets
        .get(&function.entry)
        .ok_or(CounterLoopRejection::Semantic)?;

    let mut reachable = Vec::new();
    reachable
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| CounterLoopRejection::Storage)?;
    for node in execution.instructions() {
        let state = match &node.reachability {
            InstructionReachability::Unreachable => {
                return Err(CounterLoopRejection::Unsupported);
            }
            InstructionReachability::Reachable(state) => state,
            InstructionReachability::ProofDependent { .. } => {
                return Err(CounterLoopRejection::Unsupported);
            }
        };
        if state.active_handler.is_some() || node.source.function != execution.source {
            return Err(CounterLoopRejection::Unsupported);
        }
        let instruction = binding
            .resolve_node(node)
            .ok_or(CounterLoopRejection::Semantic)?;
        reachable.push((node, instruction, state.frame));
    }

    let mut meaningful = Vec::new();
    meaningful
        .try_reserve_exact(reachable.len())
        .map_err(|_| CounterLoopRejection::Storage)?;
    for (index, (_, instruction, _)) in reachable.iter().enumerate() {
        match instruction {
            Instruction::Label { .. } | Instruction::Line { .. } => {}
            Instruction::DebugLine { .. } => return Err(CounterLoopRejection::Unsupported),
            _ => meaningful.push(index),
        }
    }
    if meaningful.len() != 13 {
        return Err(CounterLoopRejection::Unsupported);
    }
    let instruction = |ordinal: usize| {
        let index = *meaningful
            .get(ordinal)
            .ok_or(CounterLoopRejection::Semantic)?;
        reachable
            .get(index)
            .map(|(_, instruction, _)| *instruction)
            .ok_or(CounterLoopRejection::Semantic)
    };
    let source = |ordinal: usize| -> Result<InstructionSource, CounterLoopRejection> {
        let index = *meaningful
            .get(ordinal)
            .ok_or(CounterLoopRejection::Semantic)?;
        reachable
            .get(index)
            .map(|(node, _, _)| node.source)
            .ok_or(CounterLoopRejection::Semantic)
    };
    let frame = |ordinal: usize| -> Result<FrameState, CounterLoopRejection> {
        let index = *meaningful
            .get(ordinal)
            .ok_or(CounterLoopRejection::Semantic)?;
        reachable
            .get(index)
            .map(|(_, _, frame)| *frame)
            .ok_or(CounterLoopRejection::Semantic)
    };

    let Instruction::IsEqExact { fail, a, b } = instruction(0)? else {
        return Err(CounterLoopRejection::Unsupported);
    };
    if !matches!(a, Operand::Register(Register::X(1)))
        || !small_literal(b, 0)
        || frame(0)? != FrameState::NoFrame
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    let Instruction::Move {
        src: base_result,
        dst: Register::X(0),
    } = instruction(1)?
    else {
        return Err(CounterLoopRejection::Unsupported);
    };
    if !ok_atom(module, base_result) || frame(1)? != FrameState::NoFrame {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(instruction(2)?, Instruction::Return) || frame(2)? != FrameState::NoFrame {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(
        instruction(3)?,
        Instruction::Allocate {
            stack_need: 2,
            live: 2
        }
    ) || frame(3)? != FrameState::NoFrame
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(
        instruction(4)?,
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::Y(0)
        }
    ) || frame(4)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(
        instruction(5)?,
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(1)
        }
    ) || frame(5)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(instruction(6)?, Instruction::Move { src, dst: Register::X(2) } if small_literal(src, 1))
        || frame(6)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(instruction(7)?, Instruction::Move { src, dst: Register::X(1) } if small_literal(src, 1))
        || frame(7)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    let Instruction::CallExt { arity: 3, dest } = instruction(8)? else {
        return Err(CounterLoopRejection::Unsupported);
    };
    if dest.arity != 3
        || !atom_is(module, dest.module, "counters")
        || !atom_is(module, dest.function, "add")
        || frame(8)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(
        instruction(9)?,
        Instruction::GcBif2 {
            fail: Label::NO_FAIL,
            live: 0,
            bif,
            a: Operand::Register(Register::Y(0)),
            b,
            dst: Register::X(1),
        } if *bif == subtract_bif && small_literal(b, 1)
    ) || frame(9)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    if !matches!(
        instruction(10)?,
        Instruction::Move {
            src: Operand::Register(Register::Y(1)),
            dst: Register::X(0)
        }
    ) || frame(10)? != (FrameState::Open { slots: 2 })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    let deallocate_ip = source(11)?.offset.index();
    if !matches!(instruction(11)?, Instruction::Deallocate { n: 2 })
        || frame(11)? != (FrameState::Open { slots: 2 })
        || !module.is_source_atomic_tail_call_deallocation(deallocate_ip)
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    let Instruction::CallOnly { arity: 2, label } = instruction(12)? else {
        return Err(CounterLoopRejection::Unsupported);
    };
    if *label != function.entry
        || module.label_offsets.get(label).copied() != Some(entry_ip)
        || frame(12)? != FrameState::NoFrame
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    let allocate_ip = source(3)?.offset.index();
    let target_ip = *module
        .label_offsets
        .get(fail)
        .ok_or(CounterLoopRejection::Semantic)?;
    if first_executable_ip(module, target_ip, execution.instruction_range().end.index())
        != Some(allocate_ip)
    {
        return Err(CounterLoopRejection::Unsupported);
    }

    let roles = [
        CounterLoopRole::EntryGuard,
        CounterLoopRole::BaseCaseResult,
        CounterLoopRole::BaseCaseReturn,
        CounterLoopRole::Allocate,
        CounterLoopRole::SaveCounter,
        CounterLoopRole::SaveReference,
        CounterLoopRole::SetIndex,
        CounterLoopRole::SetDelta,
        CounterLoopRole::CallExt,
        CounterLoopRole::Decrement,
        CounterLoopRole::RestoreReference,
        CounterLoopRole::Deallocate,
        CounterLoopRole::CallOnly,
    ];
    let mut role_by_ip = Vec::new();
    role_by_ip
        .try_reserve_exact(roles.len())
        .map_err(|_| CounterLoopRejection::Storage)?;
    for (ordinal, role) in roles.into_iter().enumerate() {
        role_by_ip.push((source(ordinal)?.offset.index(), role));
    }

    let mut sites = Vec::new();
    sites
        .try_reserve_exact(reachable.len())
        .map_err(|_| CounterLoopRejection::Storage)?;
    let mut gc_live_hint = None;
    for (node, instruction, frame) in &reachable {
        let source = node.source;
        let role = role_by_ip
            .iter()
            .find_map(|(ip, role)| (*ip == source.offset.index()).then_some(*role))
            .unwrap_or(CounterLoopRole::Marker);
        let opcode_debit = u32::from(matches!(
            instruction,
            Instruction::CallExt { .. } | Instruction::CallOnly { .. } | Instruction::Return
        ));
        let executes_gc_live_hint = match instruction {
            Instruction::Allocate { live, .. } => Some(*live),
            Instruction::GcBif2 { live, .. } => u16::try_from(*live).ok(),
            _ => None,
        };
        if matches!(
            instruction,
            Instruction::Allocate { .. } | Instruction::GcBif2 { .. }
        ) && executes_gc_live_hint.is_none()
        {
            return Err(CounterLoopRejection::Semantic);
        }
        let frame_after = match role {
            CounterLoopRole::Allocate => FrameState::Open { slots: 2 },
            CounterLoopRole::Deallocate => FrameState::NoFrame,
            _ => *frame,
        };
        sites.push(CounterLoopSite {
            source,
            role,
            frame: *frame,
            frame_after,
            opcode_debit,
            poll_before_operation: true,
            executes_gc_live_hint,
            gc_live_hint_before: gc_live_hint,
        });
        if let Some(live) = executes_gc_live_hint {
            gc_live_hint = Some(live);
        }
    }
    let entry = sites
        .iter()
        .position(|site| site.source.offset.index() == entry_ip)
        .and_then(|ordinal| u32::try_from(ordinal).ok())
        .ok_or(CounterLoopRejection::Semantic)?;
    let source_fingerprint =
        crate::integer_recursion_before_instruction::term_control_execution_fingerprint(&execution)
            .map_err(|_| CounterLoopRejection::Semantic)?;
    let mut digest = Sha256::new();
    digest.update(b"DREAM.scoped-counter-loop.plan.v1\0");
    digest.update(source_fingerprint);
    digest.update(entry.to_le_bytes());
    digest.update((sites.len() as u64).to_le_bytes());
    for site in &sites {
        digest.update(site.source.offset.index().to_le_bytes());
        digest.update(role_tag(site.role).to_le_bytes());
        digest.update(frame_tag(site.frame).to_le_bytes());
        digest.update(frame_tag(site.frame_after).to_le_bytes());
        digest.update(site.opcode_debit.to_le_bytes());
        digest.update(u32::from(site.poll_before_operation).to_le_bytes());
        for live in [site.gc_live_hint_before, site.executes_gc_live_hint] {
            digest.update(u32::from(live.is_some()).to_le_bytes());
            digest.update(u32::from(live.unwrap_or(0)).to_le_bytes());
        }
    }
    let fingerprint = digest.finalize().into();
    drop(binding);
    Ok(CounterLoopPlan {
        execution,
        sites,
        entry,
        fingerprint,
    })
}

fn small_literal(operand: &Operand, expected: i64) -> bool {
    matches!(operand, Operand::Literal(value) if value.as_small() == Some(expected))
}

fn ok_atom(module: &DreamModule, operand: &Operand) -> bool {
    match operand {
        Operand::Literal(value) => match value.as_ref() {
            ModuleValue::Atom(atom) => atom_is(module, *atom, "ok"),
            ModuleValue::Small(_) | ModuleValue::Nil | ModuleValue::Image(_) => false,
        },
        Operand::Register(_) => false,
    }
}

fn atom_is(module: &DreamModule, atom: dreamvm_ir::ModuleAtomIndex, expected: &str) -> bool {
    module
        .atom(atom)
        .is_some_and(|actual| actual.as_str() == expected)
}

fn first_executable_ip(module: &DreamModule, start: usize, end: usize) -> Option<usize> {
    module
        .instructions
        .get(start..end)?
        .iter()
        .enumerate()
        .find(|(_, instruction)| {
            !matches!(
                instruction,
                Instruction::Label { .. } | Instruction::Line { .. }
            )
        })
        .map(|(offset, _)| start + offset)
}

fn role_tag(role: CounterLoopRole) -> u32 {
    match role {
        CounterLoopRole::Marker => 0,
        CounterLoopRole::EntryGuard => 1,
        CounterLoopRole::BaseCaseResult => 2,
        CounterLoopRole::BaseCaseReturn => 3,
        CounterLoopRole::Allocate => 4,
        CounterLoopRole::SaveCounter => 5,
        CounterLoopRole::SaveReference => 6,
        CounterLoopRole::SetIndex => 7,
        CounterLoopRole::SetDelta => 8,
        CounterLoopRole::CallExt => 9,
        CounterLoopRole::Decrement => 10,
        CounterLoopRole::RestoreReference => 11,
        CounterLoopRole::Deallocate => 12,
        CounterLoopRole::CallOnly => 13,
    }
}

fn frame_tag(frame: FrameState) -> u32 {
    match frame {
        FrameState::NoFrame => 0,
        FrameState::Open { slots } => u32::from(slots) + 1,
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{DreamModule, lower};
    use dreamvm_loader::parse_beam;

    use super::*;

    fn fixture() -> (DreamModule, BifTable) {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
            .expect("committed counters fixture parses");
        let module = lower(&representation, &bifs).expect("committed counters fixture lowers");
        (module, bifs)
    }

    fn function<'a>(module: &'a DreamModule, name: &str, arity: u32) -> &'a FunctionIr {
        module
            .functions
            .iter()
            .find(|function| {
                function.arity == arity
                    && module
                        .atom(function.name)
                        .is_some_and(|actual| actual.as_str() == name)
            })
            .expect("fixture function exists")
    }

    #[test]
    fn maintained_counter_loop_seals_complete_source_and_virtual_frame() {
        let (module, bifs) = fixture();
        let subtract = bifs
            .lookup("erlang", "-", 2)
            .expect("canonical subtract BIF");
        let plan = prepare_counter_loop_plan(&module, function(&module, "add_loop", 2), subtract)
            .expect("maintained complete counter loop matches");

        assert_eq!(plan.entry(), 0);
        assert!(plan.sites().iter().all(|site| site.poll_before_operation));
        for role in [
            CounterLoopRole::EntryGuard,
            CounterLoopRole::BaseCaseResult,
            CounterLoopRole::BaseCaseReturn,
            CounterLoopRole::Allocate,
            CounterLoopRole::SaveCounter,
            CounterLoopRole::SaveReference,
            CounterLoopRole::SetIndex,
            CounterLoopRole::SetDelta,
            CounterLoopRole::CallExt,
            CounterLoopRole::Decrement,
            CounterLoopRole::RestoreReference,
            CounterLoopRole::Deallocate,
            CounterLoopRole::CallOnly,
        ] {
            assert_eq!(
                plan.sites().iter().filter(|site| site.role == role).count(),
                1,
                "one exact source site for {role:?}"
            );
        }
        let call = plan
            .site(CounterLoopRole::CallExt)
            .expect("canonical external call site");
        assert_eq!(call.opcode_debit, 1);
        assert_eq!(call.frame, FrameState::Open { slots: 2 });
        assert_eq!(call.frame_after, FrameState::Open { slots: 2 });
        assert!(call.poll_before_operation);
        assert_eq!(call.gc_live_hint_before, Some(2));
        let decrement = plan
            .site(CounterLoopRole::Decrement)
            .expect("source decrement");
        assert_eq!(decrement.executes_gc_live_hint, Some(0));
        assert_eq!(decrement.gc_live_hint_before, Some(2));
        assert_eq!(decrement.frame_after, FrameState::Open { slots: 2 });
        let base_case = plan
            .site(CounterLoopRole::BaseCaseReturn)
            .expect("canonical zero-count return");
        assert_eq!(base_case.opcode_debit, 1);
        assert_eq!(base_case.frame, FrameState::NoFrame);
        assert_eq!(base_case.frame_after, FrameState::NoFrame);
        let close = plan
            .site(CounterLoopRole::Deallocate)
            .expect("source-atomic frame close");
        assert_eq!(close.frame, FrameState::Open { slots: 2 });
        assert_eq!(close.frame_after, FrameState::NoFrame);
        let tail = plan
            .site(CounterLoopRole::CallOnly)
            .expect("same-entry tail call");
        assert_eq!(tail.opcode_debit, 1);
        assert_eq!(tail.frame, FrameState::NoFrame);
        assert_eq!(tail.frame_after, FrameState::NoFrame);
        assert_eq!(tail.gc_live_hint_before, Some(0));
        assert_eq!(
            plan.site(CounterLoopRole::EntryGuard)
                .expect("entry guard")
                .gc_live_hint_before,
            None,
            "the entry preserves the caller hint initially and the zero hint on loopback"
        );
        assert_eq!(
            plan.site(CounterLoopRole::Allocate)
                .expect("frame allocation")
                .frame_after,
            FrameState::Open { slots: 2 }
        );
        assert!(plan.fingerprint().iter().any(|byte| *byte != 0));
        assert!(plan.retained_heap_bytes().is_some());
    }

    #[test]
    fn counter_loop_rejects_wrong_function_or_arithmetic_identity() {
        let (module, bifs) = fixture();
        let subtract = bifs
            .lookup("erlang", "-", 2)
            .expect("canonical subtract BIF");
        let add = bifs.lookup("erlang", "+", 2).expect("canonical add BIF");
        assert_eq!(
            prepare_counter_loop_plan(&module, function(&module, "run", 2), subtract).map(|_| ()),
            Err(CounterLoopRejection::Unsupported)
        );
        assert_eq!(
            prepare_counter_loop_plan(&module, function(&module, "add_loop", 2), add).map(|_| ()),
            Err(CounterLoopRejection::Unsupported)
        );
    }
}

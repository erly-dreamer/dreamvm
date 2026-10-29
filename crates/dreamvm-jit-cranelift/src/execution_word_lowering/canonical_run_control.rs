//! Source-bound operands for canonical-state native control.
//!
//! These values are compiler inputs, not a runtime operation recipe. The
//! completed-function consumer must independently derive and check every
//! emitted operand and control edge against the same bound source.

use dreamvm_bif_erlang::{BifTable, SelectedSmallArithmeticOperator};
use dreamvm_interp::StandardCost;
use dreamvm_ir::{
    ControlFlowEdgeKind, DreamModule, Instruction, Operand, Register, UnresolvedOutcomeProof,
};
use dreamvm_native_statepoint::TransactionScalarInput;
use dreamvm_native_statepoint::{TransactionPlan, TransactionPlanRejection};

/// The initial operations whose bounded operands are passed directly to their
/// semantic leaves. Unsupported sources escape before their original body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CanonicalRunOperation {
    Label,
    Line,
    TaggedTuple {
        source: u32,
        arity: u32,
        tag_coordinate: u32,
        fail: u32,
    },
    IsEqExact {
        left: u32,
        right: u32,
        kinds: u32,
        fail: u32,
    },
    IsInteger {
        source: u32,
        fail: u32,
    },
    IsTuple {
        source: u32,
        fail: u32,
    },
    IsNonemptyList {
        source: u32,
        fail: u32,
    },
    IsReference {
        source: u32,
        fail: u32,
    },
    TestArity {
        source: u32,
        arity: u32,
        fail: u32,
    },
    IsLt {
        left: u32,
        right: u32,
        kinds: u32,
        fail: u32,
    },
    SelectTupleArity {
        source: u32,
        table_coordinate: u32,
    },
    ExternalTail {
        coordinate: u32,
        arity: u32,
    },
    SelfBif {
        coordinate: u32,
        destination: u32,
    },
    IsNil {
        source: u32,
        fail: u32,
    },
    IsGe {
        left: u32,
        right: u32,
        kinds: u32,
        fail: u32,
    },
    MoveLiteral {
        coordinate: u32,
        destination: u32,
    },
    LoopRec {
        destination: u32,
        fail: u32,
    },
    LoopRecEnd {
        start: u32,
    },
    RemoveMessage,
    Wait {
        start: u32,
    },
    Send,
    PutTuple {
        destination: u32,
        operand_coordinate: u32,
    },
    SelectVal {
        source: u32,
        table_coordinate: u32,
    },
    Move {
        source: u32,
        destination: u32,
    },
    Swap {
        left: u32,
        right: u32,
    },
    TupleElement {
        source: u32,
        index: u32,
        destination: u32,
    },
    InitYregs {
        mask: u64,
    },
    Allocate {
        slots: u32,
        live: u32,
    },
    AllocateHeap {
        slots: u32,
        words: u32,
        live: u32,
    },
    GetList {
        source: u32,
        head: u32,
        tail: u32,
    },
    PutList {
        head: u32,
        tail: u32,
        destination: u32,
        kinds: u32,
    },
    Deallocate {
        slots: u32,
    },
    TestHeap {
        words: u32,
        live: u32,
    },
    TryBegin {
        y: u32,
        handler: u32,
    },
    TryEnd {
        y: u32,
    },
    LocalCall {
        label: u32,
        arity: u32,
    },
    LocalTail {
        label: u32,
        arity: u32,
        entry: u32,
    },
    CrossTail {
        label: u32,
        arity: u32,
    },
    ExternalCall {
        coordinate: u32,
        arity: u32,
    },
    FunCall {
        register: u32,
        arity: u32,
    },
    Scalar {
        operator: SelectedSmallArithmeticOperator,
        inputs: [TransactionScalarInput; 2],
        destination: u32,
        live: u32,
    },
    Return,
    BeforeSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalRunSource {
    pub(crate) ordinal: u32,
    pub(crate) ip: u32,
    pub(crate) debit: u32,
    pub(crate) operation: CanonicalRunOperation,
    pub(crate) successor: Option<u32>,
    pub(crate) failure: Option<u32>,
    pub(crate) select_targets: Vec<(u32, u32)>,
}

fn register(reg: Register) -> u32 {
    match reg {
        Register::X(index) => u32::from(index),
        Register::Y(index) => (1 << 31) | u32::from(index),
    }
}

fn register_operand(operand: &Operand) -> Option<u32> {
    match operand {
        Operand::Register(reg) => Some(register(*reg)),
        Operand::Literal(_) => None,
    }
}

/// Resolve actual bound instructions once, refusing unrepresentable IPs.
pub(crate) fn canonical_run_sources(
    module: &DreamModule,
    plan: &TransactionPlan,
    bif_table: &BifTable,
) -> Result<Vec<CanonicalRunSource>, TransactionPlanRejection> {
    let binding = plan
        .execution()
        .bind(module)
        .map_err(|_| TransactionPlanRejection::Semantic)?;
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(plan.sites().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    let mut unresolved = Vec::new();
    let maximum = plan
        .execution()
        .unresolved_outcomes()
        .len()
        .checked_mul(2)
        .ok_or(TransactionPlanRejection::Storage)?;
    unresolved
        .try_reserve_exact(maximum)
        .map_err(|_| TransactionPlanRejection::Storage)?;
    for proof in plan.execution().unresolved_outcomes() {
        if let UnresolvedOutcomeProof::AtomicTailCallDeallocation {
            deallocate_instruction,
            tail_call_instruction,
            ..
        } = proof
        {
            unresolved.push(*deallocate_instruction);
            unresolved.push(*tail_call_instruction);
        }
    }
    unresolved.sort_unstable();
    unresolved.dedup();
    for (index, site) in plan.sites().iter().enumerate() {
        let ordinal = u32::try_from(index).map_err(|_| TransactionPlanRejection::Storage)?;
        let ip = u32::try_from(site.source.offset.index())
            .map_err(|_| TransactionPlanRejection::Semantic)?;
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(TransactionPlanRejection::Semantic)?;
        let unresolved_tail = unresolved.binary_search(&site.source.offset).is_ok();
        let node = plan
            .execution()
            .instruction(site.source.offset)
            .ok_or(TransactionPlanRejection::Semantic)?;
        let initialized = site.initialized.is_some_and(|state| {
            node.term_uses()
                .iter()
                .all(|register| state.contains(*register))
        });
        let operation = if site.state.is_some() && initialized && !unresolved_tail {
            match instruction {
                Instruction::Label { .. } => Some(CanonicalRunOperation::Label),
                Instruction::Line { .. } => Some(CanonicalRunOperation::Line),
                Instruction::LoopRec { fail, dst } => Some(CanonicalRunOperation::LoopRec {
                    destination: register(*dst),
                    fail: fail.0,
                }),
                Instruction::LoopRecEnd { start } => {
                    Some(CanonicalRunOperation::LoopRecEnd { start: start.0 })
                }
                Instruction::RemoveMessage => Some(CanonicalRunOperation::RemoveMessage),
                Instruction::Wait { start } => Some(CanonicalRunOperation::Wait { start: start.0 }),
                Instruction::Send => Some(CanonicalRunOperation::Send),
                Instruction::IsInteger { src, fail } => {
                    register_operand(src).map(|source| CanonicalRunOperation::IsInteger {
                        source,
                        fail: fail.0,
                    })
                }
                Instruction::IsTuple { src, fail } => {
                    register_operand(src).map(|source| CanonicalRunOperation::IsTuple {
                        source,
                        fail: fail.0,
                    })
                }
                Instruction::IsNonemptyList { src, fail } => {
                    register_operand(src).map(|source| CanonicalRunOperation::IsNonemptyList {
                        source,
                        fail: fail.0,
                    })
                }
                Instruction::IsReference { src, fail } => {
                    register_operand(src).map(|source| CanonicalRunOperation::IsReference {
                        source,
                        fail: fail.0,
                    })
                }
                Instruction::TestArity { src, arity, fail } => {
                    register_operand(src).map(|source| CanonicalRunOperation::TestArity {
                        source,
                        arity: *arity,
                        fail: fail.0,
                    })
                }
                Instruction::IsLt { a, b, fail } => {
                    let (left, left_literal) =
                        register_operand(a).map_or((ip, true), |value| (value, false));
                    let (right, right_literal) =
                        register_operand(b).map_or((ip, true), |value| (value, false));
                    Some(CanonicalRunOperation::IsLt {
                        left,
                        right,
                        kinds: u32::from(left_literal) | (u32::from(right_literal) << 1),
                        fail: fail.0,
                    })
                }
                Instruction::SelectTupleArity { src, .. } => {
                    register_operand(src).map(|source| CanonicalRunOperation::SelectTupleArity {
                        source,
                        table_coordinate: ip,
                    })
                }
                Instruction::IsNil { src, fail } => {
                    register_operand(src).map(|source| CanonicalRunOperation::IsNil {
                        source,
                        fail: fail.0,
                    })
                }
                Instruction::IsGe { a, b, fail } => {
                    let (left, left_literal) =
                        register_operand(a).map_or((ip, true), |value| (value, false));
                    let (right, right_literal) =
                        register_operand(b).map_or((ip, true), |value| (value, false));
                    Some(CanonicalRunOperation::IsGe {
                        left,
                        right,
                        kinds: u32::from(left_literal) | (u32::from(right_literal) << 1),
                        fail: fail.0,
                    })
                }
                Instruction::IsEqExact { a, b, fail } => {
                    let (left, left_literal) =
                        register_operand(a).map_or((ip, true), |value| (value, false));
                    let (right, right_literal) =
                        register_operand(b).map_or((ip, true), |value| (value, false));
                    Some(CanonicalRunOperation::IsEqExact {
                        left,
                        right,
                        kinds: u32::from(left_literal) | (u32::from(right_literal) << 1),
                        fail: fail.0,
                    })
                }
                Instruction::IsTaggedTuple {
                    src, arity, fail, ..
                } => register_operand(src).map(|source| CanonicalRunOperation::TaggedTuple {
                    source,
                    arity: *arity,
                    tag_coordinate: ip,
                    fail: fail.0,
                }),
                Instruction::PutTuple { dst, .. } => Some(CanonicalRunOperation::PutTuple {
                    destination: register(*dst),
                    operand_coordinate: ip,
                }),
                Instruction::SelectVal { src, .. } => {
                    register_operand(src).map(|source| CanonicalRunOperation::SelectVal {
                        source,
                        table_coordinate: ip,
                    })
                }
                Instruction::Move { src, dst } => Some(match register_operand(src) {
                    Some(source) => CanonicalRunOperation::Move {
                        source,
                        destination: register(*dst),
                    },
                    None => CanonicalRunOperation::MoveLiteral {
                        coordinate: ip,
                        destination: register(*dst),
                    },
                }),
                Instruction::Swap { a, b } => Some(CanonicalRunOperation::Swap {
                    left: register(*a),
                    right: register(*b),
                }),
                Instruction::GetTupleElement { src, index, dst } => {
                    register_operand(src).map(|source| CanonicalRunOperation::TupleElement {
                        source,
                        index: *index,
                        destination: register(*dst),
                    })
                }
                Instruction::InitYregs { regs } => regs
                    .iter()
                    .try_fold(0u64, |mask, &reg| {
                        1u64.checked_shl(u32::from(reg)).map(|bit| mask | bit)
                    })
                    .map(|mask| CanonicalRunOperation::InitYregs { mask }),
                Instruction::Allocate { stack_need, live } => {
                    Some(CanonicalRunOperation::Allocate {
                        slots: u32::from(*stack_need),
                        live: u32::from(*live),
                    })
                }
                Instruction::AllocateHeap {
                    stack_need,
                    heap_need,
                    live,
                } => Some(CanonicalRunOperation::AllocateHeap {
                    slots: u32::from(*stack_need),
                    words: *heap_need,
                    live: u32::from(*live),
                }),
                Instruction::GetList { src, hd, tl } => {
                    register_operand(src).map(|source| CanonicalRunOperation::GetList {
                        source,
                        head: register(*hd),
                        tail: register(*tl),
                    })
                }
                Instruction::PutList { head, tail, dst } => {
                    let (head, head_literal) =
                        register_operand(head).map_or((ip, true), |value| (value, false));
                    let (tail, tail_literal) =
                        register_operand(tail).map_or((ip, true), |value| (value, false));
                    Some(CanonicalRunOperation::PutList {
                        head,
                        tail,
                        destination: register(*dst),
                        kinds: u32::from(head_literal) | (u32::from(tail_literal) << 1),
                    })
                }
                Instruction::Deallocate { n } => Some(CanonicalRunOperation::Deallocate {
                    slots: u32::from(*n),
                }),
                Instruction::TestHeap { heap_need, live } => {
                    Some(CanonicalRunOperation::TestHeap {
                        words: *heap_need,
                        live: *live,
                    })
                }
                Instruction::Try { y, fail } => Some(CanonicalRunOperation::TryBegin {
                    y: u32::from(*y),
                    handler: fail.0,
                }),
                Instruction::TryEnd { y } => {
                    Some(CanonicalRunOperation::TryEnd { y: u32::from(*y) })
                }
                Instruction::Call { arity, label } => Some(CanonicalRunOperation::LocalCall {
                    label: label.0,
                    arity: *arity,
                }),
                Instruction::CallOnly { arity, label }
                    if *label == plan.execution().source.entry =>
                {
                    Some(CanonicalRunOperation::LocalTail {
                        label: label.0,
                        arity: *arity,
                        entry: plan.entry(),
                    })
                }
                Instruction::CallOnly { arity, label } => Some(CanonicalRunOperation::CrossTail {
                    label: label.0,
                    arity: *arity,
                }),
                Instruction::Bif0 { dest, dst }
                    if dest.arity == 0
                        && module
                            .atom(dest.module)
                            .is_some_and(|atom| atom.as_str() == "erlang")
                        && module
                            .atom(dest.function)
                            .is_some_and(|atom| atom.as_str() == "self") =>
                {
                    Some(CanonicalRunOperation::SelfBif {
                        coordinate: ip,
                        destination: register(*dst),
                    })
                }
                Instruction::CallExtOnly { arity, .. } => {
                    Some(CanonicalRunOperation::ExternalTail {
                        coordinate: ip,
                        arity: *arity,
                    })
                }
                Instruction::CallExt { arity, .. } => Some(CanonicalRunOperation::ExternalCall {
                    coordinate: ip,
                    arity: *arity,
                }),
                Instruction::CallFun2 { arity, fun_reg } => Some(CanonicalRunOperation::FunCall {
                    register: register(*fun_reg),
                    arity: *arity,
                }),
                Instruction::Bif2 { bif, .. } | Instruction::GcBif2 { bif, .. } => {
                    let live = match instruction {
                        Instruction::GcBif2 { live, .. } if *live != u32::MAX => Some(*live),
                        Instruction::Bif2 { .. } => Some(u32::MAX),
                        _ => None,
                    };
                    bif_table
                        .selected_small_arithmetic_operator(*bif)
                        .zip(plan.scalar_interval(&binding, ordinal))
                        .zip(live)
                        .and_then(|((operator, interval), live)| {
                            (!matches!(
                                operator,
                                SelectedSmallArithmeticOperator::Divide
                                    | SelectedSmallArithmeticOperator::Remainder
                            ))
                            .then_some(
                                CanonicalRunOperation::Scalar {
                                    operator,
                                    inputs: interval.inputs(),
                                    destination: register(interval.destination()),
                                    live,
                                },
                            )
                        })
                }
                Instruction::Return => Some(CanonicalRunOperation::Return),
                _ => None,
            }
        } else {
            None
        }
        .unwrap_or(CanonicalRunOperation::BeforeSource);
        let successor = if matches!(operation, CanonicalRunOperation::Scalar { .. }) {
            plan.scalar_interval(&binding, ordinal)
                .map(|interval| interval.successors().0)
        } else {
            plan.successors(ordinal)
                .find(|edge| {
                    matches!(
                        edge.action.kind,
                        ControlFlowEdgeKind::FallThrough
                            | ControlFlowEdgeKind::CallReturn { .. }
                            | ControlFlowEdgeKind::Resume {
                                kind: dreamvm_ir::ResumeKind::RuntimeCompletion
                            }
                    ) || (matches!(operation, CanonicalRunOperation::LoopRecEnd { .. })
                        && matches!(edge.action.kind, ControlFlowEdgeKind::Jump))
                })
                .and_then(|edge| edge.ordinal)
        };
        let failure = plan
            .successors(ordinal)
            .find(|edge| matches!(edge.action.kind, ControlFlowEdgeKind::BranchFailure))
            .and_then(|edge| edge.ordinal);
        let mut select_targets = Vec::new();
        if matches!(
            operation,
            CanonicalRunOperation::SelectVal { .. }
                | CanonicalRunOperation::SelectTupleArity { .. }
        ) {
            for edge in plan.successors(ordinal) {
                let index = match &edge.action.kind {
                    ControlFlowEdgeKind::SelectCase { index } => *index,
                    ControlFlowEdgeKind::SelectDefault => u32::MAX,
                    _ => continue,
                };
                let target = edge.ordinal.ok_or(TransactionPlanRejection::Semantic)?;
                select_targets
                    .try_reserve(1)
                    .map_err(|_| TransactionPlanRejection::Storage)?;
                select_targets.push((index, target));
            }
            let case_count = match instruction {
                Instruction::SelectVal { cases, .. } => cases.len(),
                Instruction::SelectTupleArity { cases, .. } => cases.len(),
                _ => return Err(TransactionPlanRejection::Semantic),
            };
            if select_targets.len()
                != case_count
                    .checked_add(1)
                    .ok_or(TransactionPlanRejection::Storage)?
            {
                return Err(TransactionPlanRejection::Semantic);
            }
            let mut seen = Vec::new();
            seen.try_reserve_exact(case_count)
                .map_err(|_| TransactionPlanRejection::Storage)?;
            seen.resize(case_count, false);
            let mut default_seen = false;
            for &(case, _) in &select_targets {
                if case == u32::MAX {
                    if default_seen {
                        return Err(TransactionPlanRejection::Semantic);
                    }
                    default_seen = true;
                } else {
                    let slot = seen
                        .get_mut(case as usize)
                        .ok_or(TransactionPlanRejection::Semantic)?;
                    if *slot {
                        return Err(TransactionPlanRejection::Semantic);
                    }
                    *slot = true;
                }
            }
            if !default_seen || seen.contains(&false) {
                return Err(TransactionPlanRejection::Semantic);
            }
        }
        sources.push(CanonicalRunSource {
            ordinal,
            ip,
            debit: StandardCost::cost(instruction),
            operation,
            successor,
            failure,
            select_targets,
        });
    }
    Ok(sources)
}

/// Commit source structure and the original authored debit schedule. Raw BEAM,
/// BIF binding, helper schema and physical layout remain separate key inputs.
pub(crate) fn source_fingerprint(
    plan: &TransactionPlan,
    sources: &[CanonicalRunSource],
) -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"DREAM.canonical-run.source-and-cost.v1\0");
    digest.update(plan.fingerprint());
    digest.update((sources.len() as u64).to_le_bytes());
    for source in sources {
        digest.update(source.ordinal.to_le_bytes());
        digest.update(source.ip.to_le_bytes());
        digest.update(source.debit.to_le_bytes());
        let (tag, words): (u8, smallvec::SmallVec<[u64; 7]>) = match source.operation {
            CanonicalRunOperation::Label => (0, smallvec::smallvec![]),
            CanonicalRunOperation::Line => (1, smallvec::smallvec![]),
            CanonicalRunOperation::TaggedTuple {
                source,
                arity,
                tag_coordinate,
                fail,
            } => (
                2,
                smallvec::smallvec![
                    source.into(),
                    arity.into(),
                    tag_coordinate.into(),
                    fail.into()
                ],
            ),
            CanonicalRunOperation::PutTuple {
                destination,
                operand_coordinate,
            } => (
                3,
                smallvec::smallvec![destination.into(), operand_coordinate.into()],
            ),
            CanonicalRunOperation::SelectVal {
                source,
                table_coordinate,
            } => (
                4,
                smallvec::smallvec![source.into(), table_coordinate.into()],
            ),
            CanonicalRunOperation::Move {
                source,
                destination,
            } => (5, smallvec::smallvec![source.into(), destination.into()]),
            CanonicalRunOperation::Swap { left, right } => {
                (6, smallvec::smallvec![left.into(), right.into()])
            }
            CanonicalRunOperation::TupleElement {
                source,
                index,
                destination,
            } => (
                7,
                smallvec::smallvec![source.into(), index.into(), destination.into()],
            ),
            CanonicalRunOperation::InitYregs { mask } => (8, smallvec::smallvec![mask]),
            CanonicalRunOperation::Allocate { slots, live } => {
                (9, smallvec::smallvec![slots.into(), live.into()])
            }
            CanonicalRunOperation::AllocateHeap { slots, words, live } => (
                10,
                smallvec::smallvec![slots.into(), words.into(), live.into()],
            ),
            CanonicalRunOperation::Deallocate { slots } => (11, smallvec::smallvec![slots.into()]),
            CanonicalRunOperation::GetList { source, head, tail } => (
                12,
                smallvec::smallvec![source.into(), head.into(), tail.into()],
            ),
            CanonicalRunOperation::PutList {
                head,
                tail,
                destination,
                kinds,
            } => (
                13,
                smallvec::smallvec![head.into(), tail.into(), destination.into(), kinds.into()],
            ),
            CanonicalRunOperation::TestHeap { words, live } => {
                (14, smallvec::smallvec![words.into(), live.into()])
            }
            CanonicalRunOperation::TryBegin { y, handler } => {
                (15, smallvec::smallvec![y.into(), handler.into()])
            }
            CanonicalRunOperation::TryEnd { y } => (16, smallvec::smallvec![y.into()]),
            CanonicalRunOperation::LocalCall { label, arity } => {
                (17, smallvec::smallvec![label.into(), arity.into()])
            }
            CanonicalRunOperation::ExternalCall { coordinate, arity } => {
                (18, smallvec::smallvec![coordinate.into(), arity.into()])
            }
            CanonicalRunOperation::FunCall { register, arity } => {
                (19, smallvec::smallvec![register.into(), arity.into()])
            }
            CanonicalRunOperation::Scalar {
                operator,
                inputs,
                destination,
                live,
            } => {
                let operator = match operator {
                    SelectedSmallArithmeticOperator::Add => 0,
                    SelectedSmallArithmeticOperator::Subtract => 1,
                    SelectedSmallArithmeticOperator::Multiply => 2,
                    SelectedSmallArithmeticOperator::Divide => 3,
                    SelectedSmallArithmeticOperator::Remainder => 4,
                    SelectedSmallArithmeticOperator::BitAnd => 5,
                    SelectedSmallArithmeticOperator::BitOr => 6,
                    SelectedSmallArithmeticOperator::BitXor => 7,
                };
                let mut words = smallvec::smallvec![operator, destination.into(), live.into()];
                for input in inputs {
                    match input {
                        TransactionScalarInput::Register(reg) => {
                            words.push(0);
                            words.push(u64::from(register(reg)));
                        }
                        TransactionScalarInput::Small(value) => {
                            words.push(1);
                            words.push(value as u64);
                        }
                    }
                }
                (20, words)
            }
            CanonicalRunOperation::IsTuple { source, fail } => {
                (35, smallvec::smallvec![source.into(), fail.into()])
            }
            CanonicalRunOperation::IsNonemptyList { source, fail } => {
                (36, smallvec::smallvec![source.into(), fail.into()])
            }
            CanonicalRunOperation::IsReference { source, fail } => {
                (37, smallvec::smallvec![source.into(), fail.into()])
            }
            CanonicalRunOperation::TestArity {
                source,
                arity,
                fail,
            } => (
                38,
                smallvec::smallvec![source.into(), arity.into(), fail.into()],
            ),
            CanonicalRunOperation::IsLt {
                left,
                right,
                kinds,
                fail,
            } => (
                39,
                smallvec::smallvec![left.into(), right.into(), kinds.into(), fail.into()],
            ),
            CanonicalRunOperation::SelectTupleArity {
                source,
                table_coordinate,
            } => (
                40,
                smallvec::smallvec![source.into(), table_coordinate.into()],
            ),
            CanonicalRunOperation::SelfBif {
                coordinate,
                destination,
            } => (
                42,
                smallvec::smallvec![coordinate.into(), destination.into()],
            ),
            CanonicalRunOperation::ExternalTail { coordinate, arity } => {
                (41, smallvec::smallvec![coordinate.into(), arity.into()])
            }
            CanonicalRunOperation::IsInteger { source, fail } => {
                (31, smallvec::smallvec![source.into(), fail.into()])
            }
            CanonicalRunOperation::IsNil { source, fail } => {
                (32, smallvec::smallvec![source.into(), fail.into()])
            }
            CanonicalRunOperation::IsGe {
                left,
                right,
                kinds,
                fail,
            } => (
                33,
                smallvec::smallvec![left.into(), right.into(), kinds.into(), fail.into()],
            ),
            CanonicalRunOperation::MoveLiteral {
                coordinate,
                destination,
            } => (
                34,
                smallvec::smallvec![coordinate.into(), destination.into()],
            ),
            CanonicalRunOperation::LoopRec { destination, fail } => {
                (25, smallvec::smallvec![destination.into(), fail.into()])
            }
            CanonicalRunOperation::LoopRecEnd { start } => (26, smallvec::smallvec![start.into()]),
            CanonicalRunOperation::RemoveMessage => (27, smallvec::smallvec![]),
            CanonicalRunOperation::Wait { start } => (28, smallvec::smallvec![start.into()]),
            CanonicalRunOperation::Send => (29, smallvec::smallvec![]),
            CanonicalRunOperation::IsEqExact {
                left,
                right,
                kinds,
                fail,
            } => (
                24,
                smallvec::smallvec![left.into(), right.into(), kinds.into(), fail.into()],
            ),
            CanonicalRunOperation::CrossTail { label, arity } => {
                (30, smallvec::smallvec![label.into(), arity.into()])
            }
            CanonicalRunOperation::LocalTail {
                label,
                arity,
                entry,
            } => (
                23,
                smallvec::smallvec![label.into(), arity.into(), entry.into()],
            ),
            CanonicalRunOperation::Return => (21, smallvec::smallvec![]),
            CanonicalRunOperation::BeforeSource => (22, smallvec::smallvec![]),
        };
        digest.update([tag]);
        digest.update((words.len() as u64).to_le_bytes());
        for word in words {
            digest.update(word.to_le_bytes());
        }
        for successor in [source.successor, source.failure] {
            digest.update([u8::from(successor.is_some())]);
            if let Some(successor) = successor {
                digest.update(successor.to_le_bytes());
            }
        }
        digest.update((source.select_targets.len() as u64).to_le_bytes());
        for &(case, target) in &source.select_targets {
            digest.update(case.to_le_bytes());
            digest.update(target.to_le_bytes());
        }
    }
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

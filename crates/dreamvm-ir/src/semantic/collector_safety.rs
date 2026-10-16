//! Bounded collector-safety analysis: which registers hold collector-safe values at each catch_end.

use std::collections::VecDeque;
use std::mem::size_of;
use std::num::NonZeroU32;
use std::ops::Range;

use crate::{DreamModule, FunctionIr, Instruction, Operand, Register};

use super::CompletedStructuralAnalysis;
use super::types::{
    AnalysisError, ControlFlowEdge, ControlFlowEdgeKind, FrameTransfer, XRegisterClobber,
};

const COLLECTOR_SAFETY_WORDS: usize = 16;
const COLLECTOR_SAFETY_X_LIMIT: u16 = 1023;
const COLLECTOR_SAFETY_Y_LIMIT: u16 = 1024;
const COLLECTOR_SAFETY_MAX_WORK: usize = 100_000_000;
const COLLECTOR_SAFETY_MAX_BYTES: usize = 256 * 1024 * 1024;

/// One exact match-context fact that may cross a collector statepoint.
///
/// The current slice does not yet establish a concrete context type from a
/// BEAM validator proof. Retaining the fact in the common transfer state keeps
/// that later authority in one forward analysis rather than adding a parallel
/// type pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MatchContextFact {
    register: Register,
    tail_unit: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ExceptionMarker {
    Never,
    Always,
    Maybe,
}

/// Facts known at a reachable instruction before it runs.
///
/// A set bit denotes a collector-safe word, either an initialized term or a
/// known invalid sentinel. X(1023) is deliberately absent: OTP reserves it as
/// loader scratch, while this state tracks only semantic X(0)..X(1022).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CollectorSafetyKnown {
    x_safe: [u64; COLLECTOR_SAFETY_WORDS],
    pub(super) y_safe: [u64; COLLECTOR_SAFETY_WORDS],
    pub(super) exceptional_y_safe: [u64; COLLECTOR_SAFETY_WORDS],
    pub(super) exception_marker: ExceptionMarker,
    match_context: Option<MatchContextFact>,
}

impl CollectorSafetyKnown {
    pub(super) fn entry(arity: u32) -> Self {
        let mut state = Self {
            x_safe: [0; COLLECTOR_SAFETY_WORDS],
            y_safe: [0; COLLECTOR_SAFETY_WORDS],
            exceptional_y_safe: [0; COLLECTOR_SAFETY_WORDS],
            exception_marker: ExceptionMarker::Never,
            match_context: None,
        };
        for x in 0..arity.min(u32::from(COLLECTOR_SAFETY_X_LIMIT)) {
            state.set_x_safe(u16::try_from(x).expect("bounded X register"), true);
        }
        state
    }

    pub(super) fn register_safe(&self, register: Register) -> Option<bool> {
        match register {
            Register::X(index) if index < COLLECTOR_SAFETY_X_LIMIT => {
                Some(bit(&self.x_safe, usize::from(index)))
            }
            Register::Y(index) if index < COLLECTOR_SAFETY_Y_LIMIT => {
                Some(bit(&self.y_safe, usize::from(index)))
            }
            Register::Y(_) => None,
            Register::X(_) => None,
        }
    }

    fn set_register_safe(&mut self, register: Register, safe: bool) -> bool {
        match register {
            Register::X(index) if index < COLLECTOR_SAFETY_X_LIMIT => {
                set_bit(&mut self.x_safe, usize::from(index), safe);
                true
            }
            Register::Y(index) if index < COLLECTOR_SAFETY_Y_LIMIT => {
                set_bit(&mut self.y_safe, usize::from(index), safe);
                true
            }
            Register::Y(_) => false,
            Register::X(_) => false,
        }
    }

    pub(super) fn set_x_safe(&mut self, index: u16, safe: bool) {
        debug_assert!(index < COLLECTOR_SAFETY_X_LIMIT);
        set_bit(&mut self.x_safe, usize::from(index), safe);
    }

    pub(super) fn all_exceptional_y_safe(&self, slots: u16) -> bool {
        !matches!(self.exception_marker, ExceptionMarker::Never)
            && (0..slots).all(|index| bit(&self.exceptional_y_safe, usize::from(index)))
    }

    fn clear_x_from(&mut self, first: u32) {
        let first = usize::try_from(first).unwrap_or(usize::MAX);
        for index in first..usize::from(COLLECTOR_SAFETY_X_LIMIT) {
            set_bit(&mut self.x_safe, index, false);
        }
        if self.match_context.is_some_and(
            |context| matches!(context.register, Register::X(index) if usize::from(index) >= first),
        ) {
            self.match_context = None;
        }
        if first == 0 {
            self.exception_marker = ExceptionMarker::Never;
            self.exceptional_y_safe = [0; COLLECTOR_SAFETY_WORDS];
        }
    }

    pub(super) fn apply_frame_transfer(&mut self, frame: &FrameTransfer) -> bool {
        match frame {
            FrameTransfer::Preserve => true,
            FrameTransfer::Open { slots } | FrameTransfer::Close { slots } => {
                if *slots > COLLECTOR_SAFETY_Y_LIMIT {
                    return false;
                }
                self.y_safe = [0; COLLECTOR_SAFETY_WORDS];
                self.exceptional_y_safe = [0; COLLECTOR_SAFETY_WORDS];
                if matches!(
                    self.match_context,
                    Some(MatchContextFact {
                        register: Register::Y(_),
                        ..
                    })
                ) {
                    self.match_context = None;
                }
                true
            }
            FrameTransfer::Trim { words, remaining } => {
                if words
                    .checked_add(*remaining)
                    .is_none_or(|slots| slots > COLLECTOR_SAFETY_Y_LIMIT)
                {
                    return false;
                }
                self.y_safe = shift_bits_down(self.y_safe, *words);
                self.exceptional_y_safe = shift_bits_down(self.exceptional_y_safe, *words);
                if let Some(context) = self.match_context {
                    self.match_context = match context.register {
                        Register::Y(index) if index >= *words => Some(MatchContextFact {
                            register: Register::Y(index - *words),
                            tail_unit: context.tail_unit,
                        }),
                        Register::Y(_) => None,
                        Register::X(_) => Some(context),
                    };
                }
                true
            }
            FrameTransfer::Restore(restore) => {
                if restore.source_slots() > COLLECTOR_SAFETY_Y_LIMIT
                    || restore.restored_slots() > COLLECTOR_SAFETY_Y_LIMIT
                {
                    return false;
                }
                self.y_safe = shift_bits_up(self.y_safe, restore.trimmed_slots());
                self.exceptional_y_safe =
                    shift_bits_up(self.exceptional_y_safe, restore.trimmed_slots());
                if let Some(context) = self.match_context {
                    self.match_context = match context.register {
                        Register::Y(index) => index
                            .checked_add(restore.trimmed_slots())
                            .filter(|index| *index < COLLECTOR_SAFETY_Y_LIMIT)
                            .map(|index| MatchContextFact {
                                register: Register::Y(index),
                                tail_unit: context.tail_unit,
                            }),
                        Register::X(_) => Some(context),
                    };
                }
                true
            }
            FrameTransfer::ProofDependent { .. } => false,
        }
    }

    pub(super) fn merge(self, incoming: Self) -> Self {
        let (exception_marker, exceptional_y_safe) = merge_exception_state(self, incoming);
        Self {
            x_safe: and_bits(self.x_safe, incoming.x_safe),
            y_safe: and_bits(self.y_safe, incoming.y_safe),
            exceptional_y_safe,
            exception_marker,
            match_context: (self.match_context == incoming.match_context)
                .then_some(self.match_context)
                .flatten(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// The deliberately inline state gives the per-function workspace one explicit
// bounded allocation. Boxing would turn each dataflow update into a fallible
// allocation and make the peak-memory contract dependent on allocator shape.
#[allow(clippy::large_enum_variant)]
pub(super) enum CollectorSafetyState {
    Unreachable,
    ProofUnavailable,
    Known(CollectorSafetyKnown),
}

/// Tracks actual retained capacities across every simultaneously-live buffer.
///
/// Allocator rounding occurs inside `try_reserve_exact`, so the caller first
/// rejects an impossible requested capacity and then records the actual
/// retained capacity immediately after that fallible allocation. The 256 MiB
/// limit therefore bounds analysis admission and retained workspace, not an
/// allocator's transient internal over-allocation while servicing a request.
#[derive(Debug, Clone, Copy)]
pub(super) struct CollectorSafetyWorkspace {
    limit: usize,
    pub(super) retained: usize,
}

impl CollectorSafetyWorkspace {
    pub(super) const fn new(limit: usize) -> Self {
        Self { limit, retained: 0 }
    }

    pub(super) fn replace(&mut self, previous: usize, next: usize) -> Result<(), AnalysisError> {
        let retained = self
            .retained
            .checked_sub(previous)
            .and_then(|retained| retained.checked_add(next))
            .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
        if retained > self.limit {
            return Err(AnalysisError::CollectorSafetyResourceLimit);
        }
        self.retained = retained;
        Ok(())
    }

    fn preflight_replace(&self, previous: usize, next: usize) -> Result<(), AnalysisError> {
        self.retained
            .checked_sub(previous)
            .and_then(|retained| retained.checked_add(next))
            .filter(|retained| *retained <= self.limit)
            .map(|_| ())
            .ok_or(AnalysisError::CollectorSafetyResourceLimit)
    }
}

fn collector_safety_capacity_bytes<T>(capacity: usize) -> Result<usize, AnalysisError> {
    capacity
        .checked_mul(size_of::<T>())
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)
}

fn reserve_collector_safety_vec<T>(
    values: &mut Vec<T>,
    additional: usize,
    workspace: &mut CollectorSafetyWorkspace,
) -> Result<(), AnalysisError> {
    let previous = collector_safety_capacity_bytes::<T>(values.capacity())?;
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.preflight_replace(previous, collector_safety_capacity_bytes::<T>(required)?)?;
    values
        .try_reserve_exact(additional)
        .map_err(|_| AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.replace(
        previous,
        collector_safety_capacity_bytes::<T>(values.capacity())?,
    )
}

fn reserve_collector_safety_deque<T>(
    values: &mut VecDeque<T>,
    additional: usize,
    workspace: &mut CollectorSafetyWorkspace,
) -> Result<(), AnalysisError> {
    let previous = collector_safety_capacity_bytes::<T>(values.capacity())?;
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.preflight_replace(previous, collector_safety_capacity_bytes::<T>(required)?)?;
    values
        .try_reserve_exact(additional)
        .map_err(|_| AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.replace(
        previous,
        collector_safety_capacity_bytes::<T>(values.capacity())?,
    )
}

/// Per-instruction fixed-point states, indexed by function-local offset.
pub(super) struct CollectorSafetyAnalysis {
    states: Vec<CollectorSafetyState>,
}

impl CollectorSafetyAnalysis {
    pub(super) fn known_at(&self, local: usize) -> Option<&CollectorSafetyKnown> {
        match self.states.get(local)? {
            CollectorSafetyState::Known(known) => Some(known),
            CollectorSafetyState::Unreachable | CollectorSafetyState::ProofUnavailable => None,
        }
    }
}

pub(super) fn bit(words: &[u64; COLLECTOR_SAFETY_WORDS], index: usize) -> bool {
    words
        .get(index / u64::BITS as usize)
        .is_some_and(|word| word & (1_u64 << (index % u64::BITS as usize)) != 0)
}

fn set_bit(words: &mut [u64; COLLECTOR_SAFETY_WORDS], index: usize, set: bool) {
    let Some(word) = words.get_mut(index / u64::BITS as usize) else {
        return;
    };
    let mask = 1_u64 << (index % u64::BITS as usize);
    if set {
        *word |= mask;
    } else {
        *word &= !mask;
    }
}

fn and_bits(
    left: [u64; COLLECTOR_SAFETY_WORDS],
    right: [u64; COLLECTOR_SAFETY_WORDS],
) -> [u64; COLLECTOR_SAFETY_WORDS] {
    std::array::from_fn(|index| left[index] & right[index])
}

fn shift_bits_down(
    words: [u64; COLLECTOR_SAFETY_WORDS],
    amount: u16,
) -> [u64; COLLECTOR_SAFETY_WORDS] {
    let amount = usize::from(amount);
    std::array::from_fn(|target| {
        let source_bit = target * u64::BITS as usize + amount;
        let source_word = source_bit / u64::BITS as usize;
        let shift = source_bit % u64::BITS as usize;
        let lower = words.get(source_word).copied().unwrap_or(0) >> shift;
        if shift == 0 {
            lower
        } else {
            lower
                | (words.get(source_word + 1).copied().unwrap_or(0) << (u64::BITS as usize - shift))
        }
    })
}

fn shift_bits_up(
    words: [u64; COLLECTOR_SAFETY_WORDS],
    amount: u16,
) -> [u64; COLLECTOR_SAFETY_WORDS] {
    let amount = usize::from(amount);
    std::array::from_fn(|target| {
        let source_bit = target * u64::BITS as usize;
        let source_word = source_bit / u64::BITS as usize;
        let shift = amount % u64::BITS as usize;
        let whole_words = amount / u64::BITS as usize;
        let source = source_word.checked_sub(whole_words);
        let lower = source
            .and_then(|index| words.get(index))
            .copied()
            .unwrap_or(0)
            << shift;
        if shift == 0 {
            lower
        } else {
            lower
                | (source
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| words.get(index))
                    .copied()
                    .unwrap_or(0)
                    >> (u64::BITS as usize - shift))
        }
    })
}

fn merge_exception_state(
    left: CollectorSafetyKnown,
    right: CollectorSafetyKnown,
) -> (ExceptionMarker, [u64; COLLECTOR_SAFETY_WORDS]) {
    let left_has_exception = !matches!(left.exception_marker, ExceptionMarker::Never);
    let right_has_exception = !matches!(right.exception_marker, ExceptionMarker::Never);
    let has_normal = !matches!(left.exception_marker, ExceptionMarker::Always)
        || !matches!(right.exception_marker, ExceptionMarker::Always);
    let marker = match (left_has_exception || right_has_exception, has_normal) {
        (false, _) => ExceptionMarker::Never,
        (true, false) => ExceptionMarker::Always,
        (true, true) => ExceptionMarker::Maybe,
    };
    let exceptional_y_safe = match (left_has_exception, right_has_exception) {
        (true, true) => and_bits(left.exceptional_y_safe, right.exceptional_y_safe),
        (true, false) => left.exceptional_y_safe,
        (false, true) => right.exceptional_y_safe,
        (false, false) => [0; COLLECTOR_SAFETY_WORDS],
    };
    (marker, exceptional_y_safe)
}

pub(super) fn analyze_collector_safety(
    module: &DreamModule,
    range: &Range<usize>,
    function: &FunctionIr,
    structural: &CompletedStructuralAnalysis,
) -> Result<CollectorSafetyAnalysis, AnalysisError> {
    let length = range.len();
    let mut workspace = CollectorSafetyWorkspace::new(COLLECTOR_SAFETY_MAX_BYTES);

    let mut states = Vec::new();
    reserve_collector_safety_vec(&mut states, length, &mut workspace)?;
    states.resize(length, CollectorSafetyState::Unreachable);
    let mut queued = Vec::new();
    reserve_collector_safety_vec(&mut queued, length, &mut workspace)?;
    queued.resize(length, false);
    let mut queue = VecDeque::new();
    reserve_collector_safety_deque(&mut queue, length, &mut workspace)?;
    let Some(entry) = states.first_mut() else {
        return Err(AnalysisError::MissingFunctionRange {
            entry: function.entry,
        });
    };
    *entry = collector_safety_entry_state(function.arity);
    queue.push_back(0);
    queued[0] = true;

    let mut work = 0_usize;
    while let Some(local) = queue.pop_front() {
        queued[local] = false;
        let state = states[local];
        if matches!(state, CollectorSafetyState::Unreachable) {
            continue;
        }
        let offset = range.start + local;
        for edge in structural
            .edges_by_source
            .get(local)
            .ok_or(AnalysisError::IndexOverflow)?
        {
            consume_collector_safety_work(&mut work, COLLECTOR_SAFETY_MAX_WORK)?;
            let Some(target) = edge.target else {
                continue;
            };
            let target_local = target
                .index()
                .checked_sub(range.start)
                .filter(|target| *target < length)
                .ok_or(AnalysisError::IndexOverflow)?;
            let incoming = match state {
                CollectorSafetyState::Known(state) => {
                    transfer_collector_safety(&module.instructions[offset], state, edge)
                }
                CollectorSafetyState::ProofUnavailable => CollectorSafetyState::ProofUnavailable,
                CollectorSafetyState::Unreachable => {
                    unreachable!("unreachable states do not queue")
                }
            };
            let merged = merge_collector_safety_state(states[target_local], incoming);
            if merged == states[target_local] {
                continue;
            }
            states[target_local] = merged;
            if !queued[target_local] {
                queue.push_back(target_local);
                queued[target_local] = true;
            }
        }
    }

    Ok(CollectorSafetyAnalysis { states })
}

pub(super) fn collector_safety_entry_state(arity: u32) -> CollectorSafetyState {
    if arity > u32::from(COLLECTOR_SAFETY_X_LIMIT) {
        CollectorSafetyState::ProofUnavailable
    } else {
        CollectorSafetyState::Known(CollectorSafetyKnown::entry(arity))
    }
}

pub(super) fn consume_collector_safety_work(
    work: &mut usize,
    limit: usize,
) -> Result<(), AnalysisError> {
    *work = work
        .checked_add(1)
        .filter(|work| *work <= limit)
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
    Ok(())
}

pub(super) fn merge_collector_safety_state(
    existing: CollectorSafetyState,
    incoming: CollectorSafetyState,
) -> CollectorSafetyState {
    match (existing, incoming) {
        (CollectorSafetyState::Unreachable, incoming) => incoming,
        (existing, CollectorSafetyState::Unreachable) => existing,
        (CollectorSafetyState::ProofUnavailable, _)
        | (_, CollectorSafetyState::ProofUnavailable) => CollectorSafetyState::ProofUnavailable,
        (CollectorSafetyState::Known(existing), CollectorSafetyState::Known(incoming)) => {
            CollectorSafetyState::Known(existing.merge(incoming))
        }
    }
}

pub(super) fn transfer_collector_safety(
    instruction: &Instruction,
    state: CollectorSafetyKnown,
    edge: &ControlFlowEdge,
) -> CollectorSafetyState {
    if instruction_uses_out_of_range_register(instruction) {
        return CollectorSafetyState::ProofUnavailable;
    }
    let mut next = state;
    if let XRegisterClobber::From(first) = edge.transfer.x_clobber {
        next.clear_x_from(first);
    }
    if !next.apply_frame_transfer(&edge.transfer.frame) {
        return CollectorSafetyState::ProofUnavailable;
    }

    match instruction {
        Instruction::Allocate { .. } | Instruction::AllocateHeap { .. } => {}
        Instruction::InitYregs { regs } => {
            for register in regs {
                set_collector_register_safe(&mut next, Register::Y(*register), true);
                overwrite_match_context(&mut next, Register::Y(*register));
            }
        }
        Instruction::Move { src, dst } => {
            let safe = operand_collector_safe(state, src);
            let Some(safe) = safe else {
                return CollectorSafetyState::ProofUnavailable;
            };
            if !set_collector_register_safe(&mut next, *dst, safe) {
                return CollectorSafetyState::ProofUnavailable;
            }
            move_match_context(&mut next, state, src, *dst);
            if matches!(dst, Register::X(0)) && !matches!(src, Operand::Register(Register::X(0))) {
                clear_exception_marker(&mut next);
            }
        }
        Instruction::Swap { a, b } => {
            let (Some(a_safe), Some(b_safe)) = (state.register_safe(*a), state.register_safe(*b))
            else {
                return CollectorSafetyState::ProofUnavailable;
            };
            if !set_collector_register_safe(&mut next, *a, b_safe)
                || !set_collector_register_safe(&mut next, *b, a_safe)
            {
                return CollectorSafetyState::ProofUnavailable;
            }
            swap_match_context(&mut next, state, *a, *b);
            if matches!(a, Register::X(0)) || matches!(b, Register::X(0)) {
                clear_exception_marker(&mut next);
            }
        }
        _ => {
            for register in &edge.transfer.term_definitions {
                if !set_collector_register_safe(&mut next, *register, true) {
                    return CollectorSafetyState::ProofUnavailable;
                }
                overwrite_match_context(&mut next, *register);
                if matches!(register, Register::X(0)) {
                    clear_exception_marker(&mut next);
                }
            }
        }
    }

    if matches!(edge.kind, ControlFlowEdgeKind::ExceptionToHandler { .. }) {
        next.set_x_safe(0, true);
        for index in 1..=3 {
            next.set_x_safe(index, true);
        }
        next.exception_marker = ExceptionMarker::Always;
        next.exceptional_y_safe = next.y_safe;
        next.match_context = None;
    }
    CollectorSafetyState::Known(next)
}

fn instruction_uses_out_of_range_register(instruction: &Instruction) -> bool {
    let mut unsupported = false;
    instruction.visit_term_register_uses(&mut |register| {
        unsupported |= !collector_safety_register_is_semantic(register);
    });
    instruction.visit_term_register_defs(&mut |register| {
        unsupported |= !collector_safety_register_is_semantic(register);
    });
    unsupported
}

const fn collector_safety_register_is_semantic(register: Register) -> bool {
    match register {
        Register::X(index) => index < COLLECTOR_SAFETY_X_LIMIT,
        Register::Y(index) => index < COLLECTOR_SAFETY_Y_LIMIT,
    }
}

fn operand_collector_safe(state: CollectorSafetyKnown, operand: &Operand) -> Option<bool> {
    match operand {
        Operand::Literal(_) => Some(true),
        Operand::Register(register) => state.register_safe(*register),
    }
}

pub(super) fn set_collector_register_safe(
    state: &mut CollectorSafetyKnown,
    register: Register,
    safe: bool,
) -> bool {
    if !state.set_register_safe(register, safe) {
        return false;
    }
    if let Register::Y(index) = register {
        set_bit(&mut state.exceptional_y_safe, usize::from(index), safe);
    }
    true
}

fn clear_exception_marker(state: &mut CollectorSafetyKnown) {
    state.exception_marker = ExceptionMarker::Never;
    state.exceptional_y_safe = [0; COLLECTOR_SAFETY_WORDS];
}

fn overwrite_match_context(state: &mut CollectorSafetyKnown, register: Register) {
    if state
        .match_context
        .is_some_and(|context| context.register == register)
    {
        state.match_context = None;
    }
}

fn move_match_context(
    target: &mut CollectorSafetyKnown,
    source: CollectorSafetyKnown,
    operand: &Operand,
    destination: Register,
) {
    overwrite_match_context(target, destination);
    if matches!(operand, Operand::Register(register) if source.match_context.is_some_and(|context| context.register == *register))
    {
        let context = source.match_context.expect("matched context exists");
        target.match_context = Some(MatchContextFact {
            register: destination,
            tail_unit: context.tail_unit,
        });
    }
}

fn swap_match_context(
    target: &mut CollectorSafetyKnown,
    source: CollectorSafetyKnown,
    left: Register,
    right: Register,
) {
    let Some(context) = source.match_context else {
        return;
    };
    target.match_context = match context.register {
        register if register == left => Some(MatchContextFact {
            register: right,
            tail_unit: context.tail_unit,
        }),
        register if register == right => Some(MatchContextFact {
            register: left,
            tail_unit: context.tail_unit,
        }),
        _ => Some(context),
    };
}

pub(super) fn collector_safety_is_needed(
    module: &DreamModule,
    range: &Range<usize>,
    structural: &CompletedStructuralAnalysis,
) -> bool {
    structural.traversal_order.iter().any(|local| {
        matches!(
            module.instructions[range.start + local],
            Instruction::CatchEnd { .. }
        )
    })
}

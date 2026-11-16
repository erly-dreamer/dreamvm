//! Resident list continuations for reverse, suffix, and subtraction.

use std::collections::HashMap;

use dreamvm_bif_traits::{BifArgs, NativeCall};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingEquality,
    YieldingListCell, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
// ---------------------------------------------------------------------------
// lists:reverse/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// Selected lexical `lists:reverse/2` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "reverse",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_reverse_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if let Some(outcome) = try_fast_reverse_2(call, args) {
        return outcome;
    }
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_reverse(
        YieldingRootSeed::Argument(0),
        YieldingRootSeed::Argument(1),
    ))
}

const REVERSE_CELLS_PER_REDUCTION: usize = 40;
const REVERSE_FAST_MAX_CELLS: usize = 2_048;
const REVERSE_BATCH_CELLS: usize = 64;
const REVERSE_REDUCTIONS_PER_SLICE: usize = 4_000;
const REVERSE_CELLS_PER_SLICE: usize = REVERSE_CELLS_PER_REDUCTION * REVERSE_REDUCTIONS_PER_SLICE;

struct ReverseYoungWriter {
    max_cells: usize,
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for ReverseYoungWriter {
    fn write(
        &mut self,
        ctx: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        use dreamvm_bif_traits::{ExceptionSpec, NativeYoungCursorOutcome};
        use dreamvm_term::ExecutionWord;

        let mut stack_buf = [ctx.nil; 64];
        let mut heap_buf: Option<Vec<ExecutionWord>> = None;
        let mut count = 0usize;
        let mut cur = ctx.args[0];

        while let Some((head, tail)) = ctx.cursor.cons_fields(cur)? {
            if count == self.max_cells {
                return Ok(NativeYoungCursorOutcome::Fallback);
            }
            if let Some(vec) = heap_buf.as_mut() {
                if vec.try_reserve(1).is_err() {
                    return Ok(NativeYoungCursorOutcome::Fallback);
                }
                vec.push(head);
            } else if count < stack_buf.len() {
                stack_buf[count] = head;
            } else {
                let mut vec = Vec::new();
                if vec.try_reserve(128).is_err() {
                    return Ok(NativeYoungCursorOutcome::Fallback);
                }
                vec.extend_from_slice(&stack_buf);
                vec.push(head);
                heap_buf = Some(vec);
            }
            count += 1;
            cur = tail;
        }

        let extra_reductions =
            u32::try_from(count / REVERSE_CELLS_PER_REDUCTION).unwrap_or(u32::MAX);
        if cur != ctx.nil {
            return Ok(NativeYoungCursorOutcome::Exception {
                spec: ExceptionSpec::Badarg,
                extra_reductions,
            });
        }
        if count == 0 {
            return Ok(NativeYoungCursorOutcome::Return {
                word: ctx.args[1],
                extra_reductions: 0,
            });
        }

        let heads = match &heap_buf {
            Some(vec) => vec.as_slice(),
            None => &stack_buf[..count],
        };
        let mut acc = ctx.args[1];
        for &head in heads {
            acc = ctx.cursor.alloc_cons(head, acc)?;
        }
        Ok(NativeYoungCursorOutcome::Return {
            word: acc,
            extra_reductions,
        })
    }

    fn into_fallback(self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        dreamvm_bif_traits::NativeYoungCursorFallback::Yielding(start_reverse(
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(1),
        ))
    }
}

fn try_fast_reverse_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    use dreamvm_bif_traits::{ExceptionSpec, NativePinned, RegionSetListVisit, TermRefListItem};

    let rem_cells = (call.reductions_remaining() as usize)
        .saturating_mul(REVERSE_CELLS_PER_REDUCTION)
        .saturating_add(REVERSE_CELLS_PER_REDUCTION - 1);
    let max_cells = REVERSE_FAST_MAX_CELLS.min(rem_cells);

    if let Ok(Some(outcome)) =
        call.try_return_young_cursor(args, || Box::new(ReverseYoungWriter { max_cells }))
    {
        return Some(outcome);
    }

    let mut first_pin: Option<NativePinned<'call>> = None;
    let mut pins: Vec<NativePinned<'call>> = Vec::new();
    let mut improper = false;
    let mut pin_failed = false;

    let visit = args
        .with_term_ref(0, |list| {
            list.visit_list(max_cells, |item| match item {
                TermRefListItem::Element(head) => {
                    let Ok(pinned) = call.pin(head) else {
                        pin_failed = true;
                        return false;
                    };
                    if pins.is_empty() {
                        if let Some(prev) = first_pin.take() {
                            if pins.try_reserve(16).is_err() {
                                pin_failed = true;
                                return false;
                            }
                            pins.push(prev);
                            pins.push(pinned);
                        } else {
                            first_pin = Some(pinned);
                        }
                    } else {
                        if pins.try_reserve(1).is_err() {
                            pin_failed = true;
                            return false;
                        }
                        pins.push(pinned);
                    }
                    true
                }
                TermRefListItem::ImproperTail(_) => {
                    improper = true;
                    false
                }
            })
        })
        .ok()?
        .ok()?;

    if pin_failed {
        return None;
    }
    if improper {
        let elements = match visit {
            RegionSetListVisit::Stopped { elements }
            | RegionSetListVisit::Improper { elements } => elements,
            _ => return None,
        };
        let extra_reductions = u32::try_from(elements / REVERSE_CELLS_PER_REDUCTION).ok()?;
        if extra_reductions > 0 {
            call.charge_extra_reductions(extra_reductions);
        }
        return call.raise(ExceptionSpec::Badarg).ok();
    }

    let RegionSetListVisit::Proper { elements } = visit else {
        return None;
    };
    if elements == 0 {
        return call.return_argument(args, 1).ok();
    }

    let extra_reductions = u32::try_from(elements / REVERSE_CELLS_PER_REDUCTION).ok()?;
    let built = if let Some(single) = first_pin.as_ref() {
        if elements != 1 {
            return None;
        }
        call.return_built_with_pins(args, &[1], core::slice::from_ref(single), |builder| {
            let acc = builder.argument(0)?;
            let head = builder.pinned(0)?;
            let cell = builder.cons(head, acc)?;
            builder.select(cell)
        })
        .ok()?
    } else {
        let count = pins.len();
        if count != elements {
            return None;
        }
        call.return_built_with_pins(args, &[1], &pins, move |builder| {
            let mut acc = builder.argument(0)?;
            for index in 0..count {
                let head = builder.pinned(index)?;
                acc = builder.cons(head, acc)?;
            }
            builder.select(acc)
        })
        .ok()?
    };

    if extra_reductions > 0 {
        call.charge_extra_reductions(extra_reductions);
    }
    Some(built)
}

fn start_reverse(list: YieldingRootSeed, acc: YieldingRootSeed) -> YieldingBifStart {
    YieldingBifStart::new(ReverseSeed { list, acc })
}

struct ReverseSeed {
    list: YieldingRootSeed,
    acc: YieldingRootSeed,
}

impl YieldingBifSeed for ReverseSeed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [self.list, self.acc].get(index).copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [list, acc] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(ReverseContinuation {
            list: *list,
            acc: *acc,
        }))
    }
}

struct ReverseContinuation {
    list: YieldingRootId,
    acc: YieldingRootId,
}

impl ReverseContinuation {
    fn reductions_for(cells: usize) -> u32 {
        (cells / REVERSE_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one reverse slice is bounded")
    }
}

fn selected_cons_onto(
    context: &mut YieldingResumeContext<'_>,
    target: YieldingRootId,
    head: YieldingRootId,
) -> Result<(), YieldingResumeFailure> {
    context.replace_root(target, &[head, target], |builder, roots| {
        let head = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let tail = builder.existing(
            roots
                .get(1)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let list = builder.cons(head, tail)?;
        builder.select_result(list)
    })
}

fn flush_reverse_batch(
    context: &mut YieldingResumeContext<'_>,
    target: YieldingRootId,
    heads: &mut [YieldingRootId; REVERSE_BATCH_CELLS + 1],
    len: &mut usize,
) -> Result<(), YieldingResumeFailure> {
    let count = *len;
    if count == 0 {
        return Ok(());
    }
    heads[count] = target;
    context.replace_root(target, &heads[..=count], |builder, roots| {
        let mut list = builder.existing(
            roots
                .get(count)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        for ordinal in 0..count {
            let head = builder.existing(
                roots
                    .get(ordinal)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            list = builder.cons(head, list)?;
        }
        builder.select_result(list)
    })?;
    for head in heads[..count].iter().copied() {
        context.release_root(head)?;
    }
    *len = 0;
    Ok(())
}

impl YieldingBifContinuation for ReverseContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut batch = [self.acc; REVERSE_BATCH_CELLS + 1];
        let mut batch_len = 0usize;
        for scanned in 0..REVERSE_CELLS_PER_SLICE {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    flush_reverse_batch(context, self.acc, &mut batch, &mut batch_len)?;
                    context.return_root(self.acc)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Improper => {
                    for head in batch[..batch_len].iter().copied() {
                        context.release_root(head)?;
                    }
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Cons { head } => {
                    batch[batch_len] = head;
                    batch_len += 1;
                    if batch_len == REVERSE_BATCH_CELLS {
                        flush_reverse_batch(context, self.acc, &mut batch, &mut batch_len)?;
                    }
                }
            }
        }
        flush_reverse_batch(context, self.acc, &mut batch, &mut batch_len)?;
        Ok(YieldingBifStep::Yielded {
            reductions: REVERSE_REDUCTIONS_PER_SLICE as u32,
        })
    }
}

/// Selected lexical `lists:subtract/2` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "subtract",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_subtract_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_subtract())
}

const SUBTRACT_REDUCTIONS_PER_SLICE: usize = 4_000;
const SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION: usize = 32;
const SUBTRACT_INSERTIONS_PER_REDUCTION: usize = 16;
const SUBTRACT_SWEEP_CHECKS_PER_REDUCTION: usize = 8;
// DREAM assembles the kept prefix after the sweep instead of mutating a heap
// tail pointer in place. Bound that extra phase with OTP's conservative
// allocation-path rate used by `lists_append_alloc`/`lists_reverse_alloc`.
const SUBTRACT_RESULT_CELLS_PER_REDUCTION: usize = 40;

#[derive(Clone, Copy)]
enum SubtractStage {
    ValidateLhs,
    CollectRhs,
    BuildRemovals,
    SweepLhs,
    BuildResult,
}

struct RemovalEntry {
    rhs_index: usize,
    remaining: usize,
}

fn start_subtract() -> YieldingBifStart {
    YieldingBifStart::new(SubtractSeed)
}

struct SubtractSeed;

impl YieldingBifSeed for SubtractSeed {
    fn root_seed_count(&self) -> usize {
        4
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [lhs_original, lhs_cursor, rhs_cursor, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(SubtractContinuation {
            stage: SubtractStage::ValidateLhs,
            lhs_original: *lhs_original,
            lhs_cursor: *lhs_cursor,
            rhs_cursor: *rhs_cursor,
            rhs_values: Vec::new(),
            removals: HashMap::new(),
            build_index: 0,
            removals_remaining: 0,
            kept: Vec::new(),
            result: *result,
            lhs_was_empty: true,
        }))
    }
}

struct SubtractContinuation {
    stage: SubtractStage,
    lhs_original: YieldingRootId,
    lhs_cursor: YieldingRootId,
    rhs_cursor: YieldingRootId,
    rhs_values: Vec<YieldingRootId>,
    removals: HashMap<u64, Vec<RemovalEntry>>,
    build_index: usize,
    removals_remaining: usize,
    kept: Vec<YieldingRootId>,
    result: YieldingRootId,
    lhs_was_empty: bool,
}

impl SubtractContinuation {
    fn operation_limit(reductions: usize, operations_per_reduction: usize) -> usize {
        (SUBTRACT_REDUCTIONS_PER_SLICE - reductions) * operations_per_reduction
    }
    fn charge(reductions: &mut usize, operations: usize, operations_per_reduction: usize) {
        *reductions += operations / operations_per_reduction;
    }
    fn yielded(reductions: usize) -> YieldingBifStep {
        YieldingBifStep::Yielded {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded"),
        }
    }
    fn failed(
        context: &mut YieldingResumeContext<'_>,
        reductions: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded"),
        })
    }
    fn completed(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_root(self.result)?;
        Ok(YieldingBifStep::Complete {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded"),
        })
    }
    fn replace_with(
        context: &mut YieldingResumeContext<'_>,
        target: YieldingRootId,
        source: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(target, &[source], |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(value)
        })
    }
}

impl YieldingBifContinuation for SubtractContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0usize;
        loop {
            match self.stage {
                SubtractStage::ValidateLhs => {
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let mut scanned = 0;
                    while scanned < limit {
                        match context.pop_list_root(self.lhs_cursor)? {
                            YieldingListCell::Cons { head } => {
                                self.lhs_was_empty = false;
                                context.release_root(head)?;
                                scanned += 1;
                            }
                            YieldingListCell::Nil => break,
                            YieldingListCell::Improper => {
                                Self::charge(
                                    &mut reductions,
                                    scanned,
                                    SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                                );
                                return Self::failed(context, reductions);
                            }
                        }
                    }
                    Self::charge(
                        &mut reductions,
                        scanned,
                        SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                    );
                    if scanned < limit {
                        self.stage = SubtractStage::CollectRhs;
                    } else {
                        return Ok(Self::yielded(reductions));
                    }
                }
                SubtractStage::CollectRhs => {
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let mut scanned = 0;
                    while scanned < limit {
                        self.rhs_values
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        match context.pop_list_root(self.rhs_cursor)? {
                            YieldingListCell::Cons { head } => {
                                self.rhs_values.push(head);
                                scanned += 1;
                            }
                            YieldingListCell::Nil => break,
                            YieldingListCell::Improper => {
                                Self::charge(
                                    &mut reductions,
                                    scanned,
                                    SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                                );
                                return Self::failed(context, reductions);
                            }
                        }
                    }
                    Self::charge(
                        &mut reductions,
                        scanned,
                        SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                    );
                    if scanned == limit {
                        return Ok(Self::yielded(reductions));
                    }
                    if self.rhs_values.is_empty() || self.lhs_was_empty {
                        Self::replace_with(context, self.result, self.lhs_original)?;
                        return self.completed(context, reductions);
                    }
                    self.removals_remaining = self.rhs_values.len();
                    self.stage = SubtractStage::BuildRemovals;
                }
                SubtractStage::BuildRemovals => {
                    if self.build_index == self.rhs_values.len() {
                        Self::replace_with(context, self.lhs_cursor, self.lhs_original)?;
                        self.stage = SubtractStage::SweepLhs;
                        continue;
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_INSERTIONS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let end = self
                        .build_index
                        .saturating_add(limit)
                        .min(self.rhs_values.len());
                    let start = self.build_index;
                    while self.build_index < end {
                        let rhs_index = self.build_index;
                        let value = self.rhs_values[rhs_index];
                        let hash = context.root_hash(value)?;
                        self.removals
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let bucket = self.removals.entry(hash).or_default();
                        let mut found = false;
                        for entry in bucket.iter_mut() {
                            if context.roots_equal(
                                self.rhs_values[entry.rhs_index],
                                value,
                                YieldingEquality::Exact,
                            )? {
                                context.release_root(value)?;
                                entry.remaining += 1;
                                found = true;
                                break;
                            }
                        }
                        if !found {
                            bucket
                                .try_reserve(1)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            bucket.push(RemovalEntry {
                                rhs_index,
                                remaining: 1,
                            });
                        }
                        self.build_index += 1;
                    }
                    Self::charge(
                        &mut reductions,
                        self.build_index - start,
                        SUBTRACT_INSERTIONS_PER_REDUCTION,
                    );
                    if self.build_index < self.rhs_values.len() {
                        return Ok(Self::yielded(reductions));
                    }
                }
                SubtractStage::SweepLhs => {
                    if self.removals_remaining == 0 {
                        Self::replace_with(context, self.result, self.lhs_cursor)?;
                        self.stage = SubtractStage::BuildResult;
                        continue;
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_SWEEP_CHECKS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let mut checked = 0;
                    let mut ended = false;
                    while checked < limit && self.removals_remaining > 0 {
                        self.kept
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let head = match context.pop_list_root(self.lhs_cursor)? {
                            YieldingListCell::Cons { head } => head,
                            YieldingListCell::Nil => {
                                ended = true;
                                break;
                            }
                            YieldingListCell::Improper => return Self::failed(context, reductions),
                        };
                        let hash = context.root_hash(head)?;
                        let mut removed = false;
                        if let Some(bucket) = self.removals.get_mut(&hash) {
                            for entry in bucket {
                                if entry.remaining > 0
                                    && context.roots_equal(
                                        self.rhs_values[entry.rhs_index],
                                        head,
                                        YieldingEquality::Exact,
                                    )?
                                {
                                    if entry.remaining == 1 {
                                        context.release_root(self.rhs_values[entry.rhs_index])?;
                                    }
                                    entry.remaining -= 1;
                                    self.removals_remaining -= 1;
                                    removed = true;
                                    break;
                                }
                            }
                        }
                        if removed {
                            context.release_root(head)?;
                        } else {
                            self.kept.push(head);
                        }
                        checked += 1;
                    }
                    Self::charge(
                        &mut reductions,
                        checked,
                        SUBTRACT_SWEEP_CHECKS_PER_REDUCTION,
                    );
                    if self.removals_remaining == 0 {
                        Self::replace_with(context, self.result, self.lhs_cursor)?;
                        self.stage = SubtractStage::BuildResult;
                    } else if ended {
                        self.stage = SubtractStage::BuildResult;
                    } else {
                        return Ok(Self::yielded(reductions));
                    }
                }
                SubtractStage::BuildResult => {
                    if self.kept.is_empty() {
                        return self.completed(context, reductions);
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_RESULT_CELLS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let built = limit.min(self.kept.len());
                    for _ in 0..built {
                        let head = self.kept.pop().expect("subtract kept prefix is non-empty");
                        selected_cons_onto(context, self.result, head)?;
                        context.release_root(head)?;
                    }
                    Self::charge(&mut reductions, built, SUBTRACT_RESULT_CELLS_PER_REDUCTION);
                    if !self.kept.is_empty() {
                        return Ok(Self::yielded(reductions));
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------

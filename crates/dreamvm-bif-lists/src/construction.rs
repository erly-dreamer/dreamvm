//! Resident list continuations for reverse, suffix, and subtraction.

use std::collections::HashMap;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, TermRefListVisit,
};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingEquality,
    YieldingListCell, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
use dreamvm_term::RegionSetTermProjectionRejection;

fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("selected lists admission has not installed another terminal")
}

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
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_reverse(
        YieldingRootSeed::Argument(0),
        YieldingRootSeed::Argument(1),
    ))
}

const REVERSE_CELLS_PER_REDUCTION: usize = 40;
const REVERSE_REDUCTIONS_PER_SLICE: usize = 4_000;
const REVERSE_CELLS_PER_SLICE: usize = REVERSE_CELLS_PER_REDUCTION * REVERSE_REDUCTIONS_PER_SLICE;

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

fn selected_bool_atom(value: bool) -> erly_symbols::Atom {
    use std::sync::OnceLock;
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if value {
        TRUE.get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is an ASCII atom"))
            .clone()
    } else {
        FALSE
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"false").expect("false is an ASCII atom")
            })
            .clone()
    }
}

fn selected_return_bool(
    context: &mut YieldingResumeContext<'_>,
    value: bool,
) -> Result<(), YieldingResumeFailure> {
    context.return_term(&[], |builder, roots| {
        debug_assert!(roots.is_empty());
        let value = builder.atom(selected_bool_atom(value))?;
        builder.select_result(value)
    })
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

impl YieldingBifContinuation for ReverseContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for scanned in 0..REVERSE_CELLS_PER_SLICE {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    context.return_root(self.acc)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Cons { head } => {
                    selected_cons_onto(context, self.acc, head)?;
                    context.release_root(head)?;
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: REVERSE_REDUCTIONS_PER_SLICE as u32,
        })
    }
}

// ---------------------------------------------------------------------------
// lists:reverse/1 -- OTP stdlib (Erlang-implemented, calls reverse/2)
// ---------------------------------------------------------------------------

/// Selected lexical `lists:reverse/1` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "reverse",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_reverse_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let visit = args.with_term_ref(0, |list| list.visit_list(2, |_| true));
    match visit {
        Ok(Ok(TermRefListVisit::Proper { elements: 0 | 1 })) => call
            .return_argument(args, 0)
            .unwrap_or_else(|_| selected_raise(call, ExceptionSpec::RustPanic)),
        Ok(Ok(TermRefListVisit::Limit { elements: 2 }))
        | Ok(Ok(TermRefListVisit::Proper { elements: 2 }))
        | Ok(Ok(TermRefListVisit::Improper { elements: 2 })) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_reverse(
                YieldingRootSeed::Argument(0),
                YieldingRootSeed::Nil,
            ))
        }
        Ok(Ok(TermRefListVisit::Improper { elements: 0 | 1 })) => {
            selected_raise(call, ExceptionSpec::FunctionClause)
        }
        Ok(Ok(TermRefListVisit::Stopped { .. } | TermRefListVisit::Cycle { .. })) => {
            selected_raise(call, ExceptionSpec::RustPanic)
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_raise(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => selected_raise(call, ExceptionSpec::RustPanic),
        Ok(Ok(
            TermRefListVisit::Proper { .. }
            | TermRefListVisit::Improper { .. }
            | TermRefListVisit::Limit { .. },
        )) => selected_raise(call, ExceptionSpec::RustPanic),
    }
}

// ---------------------------------------------------------------------------

/// Selected lexical `lists:suffix/2` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "suffix",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_suffix_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_suffix())
}

const SUFFIX_CELLS_PER_REDUCTION: usize = 16;
const SUFFIX_REDUCTIONS_PER_SLICE: usize = 4_000;
const SUFFIX_CELLS_PER_SLICE: usize = SUFFIX_CELLS_PER_REDUCTION * SUFFIX_REDUCTIONS_PER_SLICE;

#[derive(Clone, Copy)]
enum SuffixStage {
    ReverseList,
    ReverseSuffix,
    Compare,
}

fn start_suffix() -> YieldingBifStart {
    YieldingBifStart::new(SuffixSeed)
}

struct SuffixSeed;

impl YieldingBifSeed for SuffixSeed {
    fn root_seed_count(&self) -> usize {
        4
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Nil,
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
        let [list, suffix, reversed_list, reversed_suffix] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(SuffixContinuation {
            stage: SuffixStage::ReverseList,
            list: *list,
            suffix: *suffix,
            reversed_list: *reversed_list,
            reversed_suffix: *reversed_suffix,
        }))
    }
}

struct SuffixContinuation {
    stage: SuffixStage,
    list: YieldingRootId,
    suffix: YieldingRootId,
    reversed_list: YieldingRootId,
    reversed_suffix: YieldingRootId,
}

impl SuffixContinuation {
    fn complete(
        context: &mut YieldingResumeContext<'_>,
        value: bool,
        cells: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        selected_return_bool(context, value)?;
        Ok(YieldingBifStep::Complete {
            reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
        })
    }

    fn reverse_one(
        context: &mut YieldingResumeContext<'_>,
        cursor: YieldingRootId,
        reversed: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        let cell = context.pop_list_root(cursor)?;
        if let YieldingListCell::Cons { head } = cell {
            selected_cons_onto(context, reversed, head)?;
            context.release_root(head)?;
        }
        Ok(cell)
    }
}

impl YieldingBifContinuation for SuffixContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut cells = 0;
        loop {
            match self.stage {
                SuffixStage::ReverseList => {
                    match Self::reverse_one(context, self.list, self.reversed_list)? {
                        YieldingListCell::Nil => self.stage = SuffixStage::ReverseSuffix,
                        YieldingListCell::Cons { .. } if cells == SUFFIX_CELLS_PER_SLICE => {
                            unreachable!()
                        }
                        YieldingListCell::Cons { .. } => {
                            cells += 1;
                            if cells == SUFFIX_CELLS_PER_SLICE {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                                });
                            }
                        }
                        YieldingListCell::Improper => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
                            });
                        }
                    }
                }
                SuffixStage::ReverseSuffix => {
                    match Self::reverse_one(context, self.suffix, self.reversed_suffix)? {
                        YieldingListCell::Nil => self.stage = SuffixStage::Compare,
                        YieldingListCell::Cons { .. } => {
                            cells += 1;
                            if cells == SUFFIX_CELLS_PER_SLICE {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                                });
                            }
                        }
                        YieldingListCell::Improper => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
                            });
                        }
                    }
                }
                SuffixStage::Compare => match context.pop_list_root(self.reversed_suffix)? {
                    YieldingListCell::Nil => return Self::complete(context, true, cells),
                    YieldingListCell::Improper => unreachable!("a built reversed suffix is proper"),
                    YieldingListCell::Cons { head: suffix_head } => {
                        match context.pop_list_root(self.reversed_list)? {
                            YieldingListCell::Cons { head: list_head } => {
                                let equal = context.roots_equal(
                                    suffix_head,
                                    list_head,
                                    YieldingEquality::Exact,
                                )?;
                                context.release_root(suffix_head)?;
                                context.release_root(list_head)?;
                                cells += 1;
                                if !equal {
                                    return Self::complete(context, false, cells);
                                }
                                if cells == SUFFIX_CELLS_PER_SLICE {
                                    return Ok(YieldingBifStep::Yielded {
                                        reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                                    });
                                }
                            }
                            YieldingListCell::Nil | YieldingListCell::Improper => {
                                context.release_root(suffix_head)?;
                                return Self::complete(context, false, cells);
                            }
                        }
                    }
                },
            }
        }
    }
}

// ---------------------------------------------------------------------------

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
                        bucket
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let mut found = false;
                        for entry in bucket.iter_mut() {
                            if context.roots_equal(
                                self.rhs_values[entry.rhs_index],
                                value,
                                YieldingEquality::Exact,
                            )? {
                                entry.remaining += 1;
                                found = true;
                                break;
                            }
                        }
                        if !found {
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

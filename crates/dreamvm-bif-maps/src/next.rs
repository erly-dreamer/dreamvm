//! Resident map iterator production for the loaded OTP maps module.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotBatchStep, YieldingMapSnapshotDirection, YieldingMapSnapshotId,
    YieldingMapSnapshotOrder, YieldingMapSnapshotRole, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed, YieldingSemanticPurpose,
    YieldingSemanticResult, YieldingSemanticStep,
};
use dreamvm_term::LexicalTermClass;

/// Produce the next resident iterator chain or association list.
#[dreamvm_bif_macro::bif(
    module = "erts_internal",
    name = "map_next",
    arity = 3,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn map_next_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed { enumeration: None }))
}

pub(crate) fn selected_map_enumeration_start(role: YieldingMapSnapshotRole) -> YieldingBifStart {
    assert!(matches!(
        role,
        YieldingMapSnapshotRole::Key | YieldingMapSnapshotRole::Value
    ));
    YieldingBifStart::new(Seed {
        enumeration: Some(role),
    })
}

struct Seed {
    enumeration: Option<YieldingMapSnapshotRole>,
}
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        6
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            if self.enumeration.is_some() {
                YieldingRootSeed::Nil
            } else {
                YieldingRootSeed::Argument(0)
            },
            YieldingRootSeed::Argument(if self.enumeration.is_some() { 0 } else { 1 }),
            if self.enumeration.is_some() {
                YieldingRootSeed::Nil
            } else {
                YieldingRootSeed::Argument(2)
            },
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path, map, mode, entries, output, reversed] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Next {
            path: *path,
            map: *map,
            mode: *mode,
            entries: *entries,
            output: *output,
            reversed: *reversed,
            enumeration: self.enumeration,
            phase: Phase::Validate,
            list: false,
            ordered: false,
            snapshot: None,
            wanted: None,
            scan: None,
            item: None,
            key: None,
            value: None,
            pair_count: 0,
            large: false,
            path_digits: [0; 2],
            rows: Vec::new(),
            hashes: Vec::new(),
            heap_build: 0,
            heap_end: 0,
            sift: 0,
            child: 0,
            path_scan: None,
            emit: 0,
            emit_end: 0,
        }))
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Validate,
    ReverseKeys,
    Open,
    Snapshot,
    NextKey,
    Scan,
    Convert,
    Build,
    Collect,
    Sort,
    SiftChild,
    SiftRoot,
    Path,
    Emit,
}
#[derive(Clone, Copy)]
struct Row {
    item: YieldingRootId,
    key: YieldingRootId,
    hash: u64,
}

struct Next {
    enumeration: Option<YieldingMapSnapshotRole>,
    path: YieldingRootId,
    map: YieldingRootId,
    mode: YieldingRootId,
    entries: YieldingRootId,
    output: YieldingRootId,
    reversed: YieldingRootId,
    phase: Phase,
    list: bool,
    ordered: bool,
    snapshot: Option<YieldingMapSnapshotId>,
    wanted: Option<YieldingRootId>,
    scan: Option<YieldingRootId>,
    item: Option<YieldingRootId>,
    key: Option<YieldingRootId>,
    value: Option<YieldingRootId>,
    pair_count: usize,
    large: bool,
    path_digits: [u64; 2],
    rows: Vec<Row>,
    hashes: Vec<u64>,
    heap_build: usize,
    heap_end: usize,
    sift: usize,
    child: usize,
    path_scan: Option<dreamvm_term::SelectedMapIterationPath>,
    emit: usize,
    emit_end: usize,
}

impl Next {
    fn badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete { reductions })
    }
    fn compare_rows(
        &self,
        left: usize,
        right: usize,
        context: &mut YieldingResumeContext<'_>,
        reductions: &mut u32,
    ) -> Result<Option<core::cmp::Ordering>, YieldingResumeFailure> {
        let left = self.rows[left];
        let right = self.rows[right];
        let order = dreamvm_term::selected_map_iteration_route_order(left.hash).cmp(
            &dreamvm_term::selected_map_iteration_route_order(right.hash),
        );
        if order != core::cmp::Ordering::Equal {
            return Ok(Some(order));
        }
        match context.advance_semantic_pair(
            left.key,
            right.key,
            YieldingSemanticPurpose::TotalOrder,
            64,
        )? {
            YieldingSemanticStep::Pending { reductions: work } => {
                *reductions = reductions.saturating_add(work);
                Ok(None)
            }
            YieldingSemanticStep::Ready {
                result: YieldingSemanticResult::Ordering(order),
                reductions: work,
            } => {
                *reductions = reductions.saturating_add(work);
                if order == core::cmp::Ordering::Equal {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
                Ok(Some(order))
            }
            _ => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    fn clear_pair(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        for root in [&mut self.item, &mut self.key, &mut self.value] {
            if let Some(root) = root.take() {
                context.release_root(root)?;
            }
        }
        Ok(())
    }
}

impl YieldingBifContinuation for Next {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // `steps` bounds the slice; `billed` is what OTP charges the call. A
        // single `next` is an ordinary light BIF whose body bills nothing; a
        // listing bills one reduction a pair.
        let mut steps: u32 = 0;
        let mut billed = 0_u32;
        let step_limit: u32 = if self.large && self.list { 4096 } else { 256 };
        while steps < step_limit {
            steps += 1;
            match self.phase {
                Phase::Validate => {
                    let LexicalTermClass::Map { pairs } = context.etf_term_class(self.map)? else {
                        return self.badarg(context, billed);
                    };
                    self.list = self.enumeration.is_some()
                        || match context.etf_term_class(self.mode)? {
                            LexicalTermClass::Nil | LexicalTermClass::ListCell => true,
                            LexicalTermClass::Atom
                                if context
                                    .atom_identity(self.mode)?
                                    .is_some_and(|atom| atom.as_str() == "iterator") =>
                            {
                                false
                            }
                            _ => return self.badarg(context, billed),
                        };
                    let path_class = context.etf_term_class(self.path)?;
                    self.ordered = !self.list
                        && matches!(
                            path_class,
                            LexicalTermClass::Nil | LexicalTermClass::ListCell
                        );
                    self.pair_count = pairs;
                    self.large = pairs > 32 && !self.ordered;
                    if !self.ordered && self.enumeration.is_none() {
                        if let Some(path) = context.small_integer(self.path)? {
                            if pairs <= 32 {
                                if path < 0 || path as u64 > pairs as u64 {
                                    return self.badarg(context, billed);
                                }
                            } else {
                                // OTP unsigned_val drops its immediate tag. DREAM's
                                // wider small storage must still follow OTP's range.
                                let payload_bits = usize::BITS - 4;
                                let minimum = -(1_i64 << (payload_bits - 1));
                                if path < 0 && path < minimum {
                                    return self.badarg(context, billed);
                                }
                                self.path_digits = [
                                    if path < 0 {
                                        path as u64 & ((1_u64 << payload_bits) - 1)
                                    } else {
                                        path as u64
                                    },
                                    0,
                                ];
                            }
                        } else if pairs > 32 {
                            use dreamvm_term::RegionSetIntegerSignMagnitude as Sign;
                            self.path_digits = match context.integer_sign_magnitude(self.path)? {
                                Sign::Nonnegative(value) => [value, 0],
                                Sign::PositiveOverflow => {
                                    let mut digits = [0; 2];
                                    if context
                                        .copy_integer_limb_window(self.path, 0, &mut digits)?
                                        .is_none()
                                    {
                                        return Err(YieldingResumeFailure::BackendInvariant);
                                    }
                                    // Higher digits are ignored after a leaf, as
                                    // in OTP's packed path walk. Existing hashes
                                    // have only sixteen routing nibbles.
                                    digits
                                }
                                _ => return self.badarg(context, billed),
                            };
                        } else {
                            return self.badarg(context, billed);
                        }
                    }
                    if self.large {
                        if self.rows.capacity() < pairs {
                            self.rows
                                .try_reserve_exact(pairs - self.rows.len())
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                        }
                        if self.hashes.capacity() < pairs {
                            self.hashes
                                .try_reserve_exact(pairs - self.hashes.len())
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                        }
                    }
                    if self.list {
                        let target = if self.large {
                            self.output
                        } else {
                            self.entries
                        };
                        context.replace_root(target, &[self.mode], |builder, roots| {
                            let tail = builder.existing(roots.get(0).unwrap())?;
                            builder.select_result(tail)
                        })?;
                    } else {
                        context.replace_root(self.output, &[], |builder, _| {
                            let none = builder.atom(erly_symbols::Atom::known("none"))?;
                            builder.select_result(none)
                        })?;
                    }
                    self.phase = if self.ordered {
                        Phase::ReverseKeys
                    } else {
                        Phase::Open
                    };
                }
                Phase::ReverseKeys => {
                    if self.wanted.is_none() {
                        match context.pop_list_root(self.path)? {
                            YieldingListCell::Nil => {
                                self.path = self.reversed;
                                self.phase = Phase::Open;
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.wanted = Some(head),
                            YieldingListCell::Improper => return self.badarg(context, billed),
                        }
                    }
                    let key = self.wanted.unwrap();
                    context.replace_root(
                        self.reversed,
                        &[key, self.reversed],
                        |builder, roots| {
                            let key = builder.existing(roots.get(0).unwrap())?;
                            let tail = builder.existing(roots.get(1).unwrap())?;
                            let list = builder.cons(key, tail)?;
                            builder.select_result(list)
                        },
                    )?;
                    context.release_root(key)?;
                    self.wanted = None;
                }
                Phase::Open => {
                    let (direction, role) = if !self.large
                        && let Some(role) = self.enumeration
                    {
                        (YieldingMapSnapshotDirection::Reverse, role)
                    } else if (self.list && self.enumeration.is_none()) || self.ordered {
                        (
                            YieldingMapSnapshotDirection::Reverse,
                            YieldingMapSnapshotRole::Association,
                        )
                    } else {
                        (
                            YieldingMapSnapshotDirection::Forward,
                            YieldingMapSnapshotRole::Association,
                        )
                    };
                    // Large unordered producers already order all rows by
                    // routing hash and exact collision keys in Collect/Sort.
                    // Keep the complete association schedule in representation
                    // order instead of sorting the same keys beforehand.
                    let order = if self.large && !self.ordered {
                        YieldingMapSnapshotOrder::Representation
                    } else {
                        YieldingMapSnapshotOrder::ExactKey
                    };
                    self.snapshot = context.open_map_snapshot(self.map, direction, role, order)?;
                    if self.snapshot.is_none() {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    self.phase = Phase::Snapshot;
                }
                Phase::Snapshot => {
                    match context.advance_map_snapshot_batch(
                        self.snapshot.unwrap(),
                        self.entries,
                        64,
                    )? {
                        YieldingMapSnapshotBatchStep::Pending { .. } => {
                            return Ok(YieldingBifStep::Yielded { reductions: billed });
                        }
                        YieldingMapSnapshotBatchStep::Advanced {
                            associations,
                            has_more: true,
                        } => {
                            steps = steps.saturating_add(associations.max(1) as u32);
                            if self.list {
                                billed = billed.saturating_add(associations as u32);
                            }
                        }
                        YieldingMapSnapshotBatchStep::End => {
                            if self.list && !self.large {
                                context.return_root(self.entries)?;
                                return Ok(YieldingBifStep::Complete { reductions: billed });
                            }
                            self.phase = if self.large {
                                Phase::Collect
                            } else if self.ordered {
                                Phase::NextKey
                            } else {
                                Phase::Convert
                            };
                        }
                        YieldingMapSnapshotBatchStep::Advanced {
                            associations,
                            has_more: false,
                        } => {
                            if self.list {
                                billed = billed.saturating_add(associations as u32);
                            }
                            if self.list && !self.large {
                                context.return_root(self.entries)?;
                                return Ok(YieldingBifStep::Complete { reductions: billed });
                            }
                            self.phase = if self.large {
                                Phase::Collect
                            } else if self.ordered {
                                Phase::NextKey
                            } else {
                                Phase::Convert
                            };
                        }
                    }
                }
                Phase::Collect => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.entries)? {
                            YieldingListCell::Nil => {
                                if self.rows.len() != self.pair_count {
                                    return Err(YieldingResumeFailure::BackendInvariant);
                                }
                                self.heap_build = self.rows.len() / 2;
                                self.heap_end = self.rows.len();
                                self.phase = Phase::Sort;
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Improper => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    }
                    if self.key.is_none() {
                        self.key = Some(context.retain_tuple_element(self.item.unwrap(), 0)?);
                    }
                    let key = self.key.unwrap();
                    match context.advance_semantic_pair(
                        key,
                        key,
                        YieldingSemanticPurpose::ExactHash,
                        64,
                    )? {
                        // The pair reserved capacity or spent its work grant;
                        // ask again in this slice. Every pass counts a step.
                        YieldingSemanticStep::Pending { .. } => continue,
                        YieldingSemanticStep::Ready {
                            result: YieldingSemanticResult::Hash(hash),
                            reductions: work,
                        } => {
                            steps = steps.saturating_add(work);
                            if self.rows.len() >= self.pair_count {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                            self.rows.push(Row {
                                item: self.item.take().unwrap(),
                                key: self.key.take().unwrap(),
                                hash,
                            });
                            self.hashes.push(hash);
                        }
                        _ => return Err(YieldingResumeFailure::BackendInvariant),
                    }
                }
                Phase::Sort => {
                    if self.heap_build > 0 {
                        self.heap_build -= 1;
                        self.sift = self.heap_build;
                    } else if self.heap_end > 1 {
                        self.heap_end -= 1;
                        self.rows.swap(0, self.heap_end);
                        self.hashes.swap(0, self.heap_end);
                        self.sift = 0;
                    } else {
                        self.path_scan = Some(dreamvm_term::SelectedMapIterationPath::new(
                            self.path_digits,
                            self.list,
                            self.rows.len(),
                        ));
                        self.phase = Phase::Path;
                        continue;
                    }
                    self.phase = Phase::SiftChild;
                }
                Phase::SiftChild => {
                    // Heap construction and extraction move only source-free
                    // IDs. Each comparison and swap occupies a charged step.
                    while steps < step_limit {
                        let Some(left) = self.sift.checked_mul(2).and_then(|n| n.checked_add(1))
                        else {
                            self.phase = Phase::Sort;
                            break;
                        };
                        if left >= self.heap_end {
                            self.phase = Phase::Sort;
                            break;
                        }
                        let right = left + 1;
                        self.child = left;
                        if right < self.heap_end {
                            let Some(order) =
                                self.compare_rows(left, right, context, &mut steps)?
                            else {
                                self.phase = Phase::SiftChild;
                                break;
                            };
                            if order == core::cmp::Ordering::Less {
                                self.child = right;
                            }
                        }
                        let Some(order) =
                            self.compare_rows(self.sift, self.child, context, &mut steps)?
                        else {
                            self.phase = Phase::SiftRoot;
                            break;
                        };
                        if order == core::cmp::Ordering::Less {
                            self.rows.swap(self.sift, self.child);
                            self.hashes.swap(self.sift, self.child);
                            self.sift = self.child;
                            steps += 1;
                            if self.list && steps.is_multiple_of(16) {
                                billed = billed.saturating_add(1);
                            }
                        } else {
                            self.phase = Phase::Sort;
                            break;
                        }
                    }
                }
                Phase::SiftRoot => {
                    let Some(order) =
                        self.compare_rows(self.sift, self.child, context, &mut steps)?
                    else {
                        continue;
                    };
                    if order == core::cmp::Ordering::Less {
                        self.rows.swap(self.sift, self.child);
                        self.hashes.swap(self.sift, self.child);
                        self.sift = self.child;
                        self.phase = Phase::SiftChild;
                    } else {
                        self.phase = Phase::Sort;
                    }
                }
                Phase::Path => match self.path_scan.as_mut().unwrap().step(&self.hashes) {
                    dreamvm_term::SelectedMapIterationPathStep::Pending => {}
                    dreamvm_term::SelectedMapIterationPathStep::Badarg => {
                        return self.badarg(context, billed);
                    }
                    dreamvm_term::SelectedMapIterationPathStep::Ready { ordinal } => {
                        self.emit = if self.list {
                            ordinal
                        } else {
                            self.rows.len() - 1
                        };
                        self.emit_end = if self.list { 0 } else { ordinal };
                        self.phase = Phase::Emit;
                    }
                },
                Phase::Emit => {
                    let row = self.rows[self.emit];
                    if self.item.is_none() {
                        self.item = Some(row.item);
                    }
                    if self.key.is_none() {
                        self.key = Some(row.key);
                    }
                    self.phase = Phase::Build;
                }
                Phase::NextKey => {
                    if self.wanted.is_none() {
                        match context.pop_list_root(self.path)? {
                            YieldingListCell::Nil => {
                                context.return_root(self.output)?;
                                return Ok(YieldingBifStep::Complete { reductions: billed });
                            }
                            YieldingListCell::Cons { head } => self.wanted = Some(head),
                            YieldingListCell::Improper => return self.badarg(context, billed),
                        }
                    }
                    if self.scan.is_none() {
                        self.scan = Some(context.retain_root(self.entries)?);
                    }
                    self.phase = Phase::Scan;
                }
                Phase::Scan => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.scan.unwrap())? {
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Nil => return self.badarg(context, billed),
                            YieldingListCell::Improper => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    }
                    if self.key.is_none() {
                        self.key = Some(context.retain_tuple_element(self.item.unwrap(), 0)?);
                    }
                    match context.advance_semantic_pair(
                        self.wanted.unwrap(),
                        self.key.unwrap(),
                        YieldingSemanticPurpose::ExactEquality,
                        64,
                    )? {
                        // The pair reserved capacity or spent its work grant;
                        // ask again in this slice. Every pass counts a step.
                        YieldingSemanticStep::Pending { .. } => continue,
                        YieldingSemanticStep::Ready {
                            result: YieldingSemanticResult::Equality(false),
                            reductions: work,
                        } => {
                            steps = steps.saturating_add(work);
                            self.clear_pair(context)?;
                        }
                        YieldingSemanticStep::Ready {
                            result: YieldingSemanticResult::Equality(true),
                            reductions: work,
                        } => {
                            steps = steps.saturating_add(work);
                            self.phase = Phase::Build;
                        }
                        _ => return Err(YieldingResumeFailure::BackendInvariant),
                    }
                }
                Phase::Convert => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.entries)? {
                            YieldingListCell::Nil => {
                                context.return_root(self.output)?;
                                return Ok(YieldingBifStep::Complete { reductions: billed });
                            }
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Improper => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    }
                    self.phase = Phase::Build;
                }
                Phase::Build => {
                    let item = self.item.unwrap();
                    if self.key.is_none() {
                        self.key = Some(context.retain_tuple_element(item, 0)?);
                    }
                    if self.value.is_none() {
                        self.value = Some(context.retain_tuple_element(item, 1)?);
                    }
                    let key = self.wanted.unwrap_or(self.key.unwrap());
                    let list = self.large && self.list;
                    let enumeration = self.enumeration;
                    context.replace_root(
                        self.output,
                        &[key, self.value.unwrap(), self.output],
                        |builder, roots| {
                            let key = builder.existing(roots.get(0).unwrap())?;
                            let value = builder.existing(roots.get(1).unwrap())?;
                            let tail = builder.existing(roots.get(2).unwrap())?;
                            let result = if let Some(role) = enumeration {
                                let element = match role {
                                    YieldingMapSnapshotRole::Key => key,
                                    YieldingMapSnapshotRole::Value => value,
                                    YieldingMapSnapshotRole::Association => {
                                        unreachable!("enumeration seed restricts its role")
                                    }
                                };
                                builder.cons(element, tail)?
                            } else if list {
                                let association = builder.tuple(&[key, value])?;
                                builder.cons(association, tail)?
                            } else {
                                builder.tuple(&[key, value, tail])?
                            };
                            builder.select_result(result)
                        },
                    )?;
                    self.clear_pair(context)?;
                    if self.large {
                        if self.list {
                            billed = billed.saturating_add(1);
                        }
                        if self.emit == self.emit_end {
                            context.return_root(self.output)?;
                            return Ok(YieldingBifStep::Complete { reductions: billed });
                        }
                        self.emit -= 1;
                        self.phase = Phase::Emit;
                        continue;
                    }
                    if let Some(wanted) = self.wanted.take() {
                        context.release_root(wanted)?;
                    }
                    if let Some(scan) = self.scan.take() {
                        context.release_root(scan)?;
                    }
                    self.phase = if self.ordered {
                        Phase::NextKey
                    } else {
                        Phase::Convert
                    };
                }
            }
        }
        Ok(YieldingBifStep::Yielded { reductions: billed })
    }
}

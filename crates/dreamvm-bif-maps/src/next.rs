//! Resident map iterator production for the loaded OTP maps module.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotBatchStep, YieldingMapSnapshotDirection, YieldingMapSnapshotId,
    YieldingMapSnapshotOrder, YieldingMapSnapshotRole, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::LexicalTermClass;

/// Produce one iterator batch or list-mode association batch.
///
/// Resume with the returned opaque path and retained map until the tail is
/// `none` or the list is complete. Ordered batches retain the untouched key
/// tail; keys beyond this batch are looked up only by the next invocation.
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
            allowance: None,
            quota: 0,
            remaining: 0,
            batch_start: 0,
            batch_end: 0,
            next_ordinal: None,
            admitted: 0,
            ordered_more: false,
            enumeration_units: 0,
            physical: false,
            run: None,
            run_position: 0,
            run_admit: 0,
            snapshot_map: None,
            batch: Vec::new(),
            union_more: false,
        }))
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Validate,
    ReverseKeys,
    OrderedTail,
    Open,
    Snapshot,
    NextKey,
    Scan,
    Convert,
    Build,
    Enumerate,
    Collect,
    Sort,
    SiftChild,
    Path,
    Admit,
    Encode,
    Tail,
    Emit,
    Finish,
    UnionSelect,
    UnionOpen,
    UnionSnapshot,
    UnionCollect,
    UnionAdmit,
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
    allowance: Option<u32>,
    quota: usize,
    remaining: usize,
    batch_start: usize,
    batch_end: usize,
    next_ordinal: Option<usize>,
    admitted: usize,
    ordered_more: bool,
    enumeration_units: u64,
    physical: bool,
    run: Option<dreamvm_term::PreparedResidentMapIterationRun>,
    run_position: usize,
    run_admit: usize,
    snapshot_map: Option<YieldingRootId>,
    batch: Vec<Row>,
    union_more: bool,
}

impl Next {
    fn has_more(&self) -> bool {
        if self.physical {
            self.union_more
        } else {
            self.next_ordinal.is_some()
        }
    }
    fn badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete { reductions: 0 })
    }
    fn compare_rows(
        &self,
        left: usize,
        right: usize,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<core::cmp::Ordering, YieldingResumeFailure> {
        let left = self.rows[left];
        let right = self.rows[right];
        let order = dreamvm_term::selected_map_iteration_route_order(left.hash).cmp(
            &dreamvm_term::selected_map_iteration_route_order(right.hash),
        );
        if order != core::cmp::Ordering::Equal {
            return Ok(order);
        }
        let order = context.roots_total_cmp(left.key, right.key)?;
        if order == core::cmp::Ordering::Equal {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        Ok(order)
    }

    fn success_reductions(&self) -> u32 {
        let allowance = self.allowance.expect("the original invocation has a grant");
        if self.ordered {
            if self.ordered_more {
                allowance
            } else {
                allowance.min((self.admitted as u32).saturating_mul(32))
            }
        } else if self.large {
            // OTP preserves the original allowance when a collision node
            // extends its remaining element count. Never split that node.
            ((self.quota - self.remaining) as u32) * 4
        } else {
            0
        }
    }

    fn consume_enumeration_unit(&mut self) -> Option<YieldingBifStep> {
        let allowance = self
            .allowance
            .expect("the current YCF invocation has a grant");
        // OTP-29.0.5 builds hashmap_keys/values with YCF -f: only the
        // association loop consumes units. Recursive auto-yield's terminal
        // return instrumentation does not apply to these generated helpers.
        self.enumeration_units += 1;
        if self.enumeration_units >= u64::from(allowance) * 15 {
            // YCF decrements before its <=0 test. The selected phase already
            // names the deferred body, so the consumed unit is not replayed.
            let reductions = allowance.min((self.enumeration_units / 15) as u32);
            self.allowance = None;
            Some(YieldingBifStep::BudgetExhausted { reductions })
        } else {
            None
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
        // `steps` bounds private work. Only the original logical invocation
        // authorizes traversal debits or a true public trap/refill.
        if self.allowance.is_none() {
            self.allowance = Some(context.reductions_remaining()?);
            self.enumeration_units = 0;
        }
        let mut steps: u32 = 0;
        let step_limit: u32 = if self.large && self.list { 4096 } else { 256 };
        while steps < step_limit {
            steps += 1;
            match self.phase {
                Phase::Validate => {
                    let LexicalTermClass::Map { pairs } = context.etf_term_class(self.map)? else {
                        return self.badarg(context);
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
                            _ => return self.badarg(context),
                        };
                    let path_class = context.etf_term_class(self.path)?;
                    self.ordered = !self.list
                        && matches!(
                            path_class,
                            LexicalTermClass::Nil | LexicalTermClass::ListCell
                        );
                    self.pair_count = pairs;
                    self.large = pairs > 32 && !self.ordered;
                    let allowance = self.allowance.expect("the original invocation has a grant");
                    self.quota = if self.enumeration.is_some() {
                        pairs
                    } else if self.ordered {
                        (allowance / 32).max(1) as usize
                    } else {
                        pairs.min((allowance / 4).max(1) as usize)
                    };
                    if !self.ordered && self.enumeration.is_none() {
                        if let Some(path) = context.small_integer(self.path)? {
                            if pairs <= 32 {
                                if path < 0 || path as u64 > pairs as u64 {
                                    return self.badarg(context);
                                }
                            } else {
                                // OTP unsigned_val drops its immediate tag. DREAM's
                                // wider small storage must still follow OTP's range.
                                let payload_bits = usize::BITS - 4;
                                let minimum = -(1_i64 << (payload_bits - 1));
                                if path < 0 && path < minimum {
                                    return self.badarg(context);
                                }
                                if path == 0 {
                                    self.quota = self.quota.min(32);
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
                                _ => return self.badarg(context),
                            };
                        } else {
                            return self.badarg(context);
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
                    } else if self.large {
                        self.remaining = self.quota;
                        Phase::UnionSelect
                    } else {
                        Phase::Open
                    };
                }
                Phase::ReverseKeys => {
                    if self.admitted == self.quota {
                        self.phase = Phase::OrderedTail;
                        continue;
                    }
                    if self.wanted.is_none() {
                        match context.pop_list_root(self.path)? {
                            YieldingListCell::Nil => {
                                self.phase = Phase::OrderedTail;
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.wanted = Some(head),
                            YieldingListCell::Improper => return self.badarg(context),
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
                    self.admitted += 1;
                }
                Phase::OrderedTail => {
                    self.ordered_more = match context.etf_term_class(self.path)? {
                        LexicalTermClass::Nil => false,
                        LexicalTermClass::ListCell => true,
                        _ => return self.badarg(context),
                    };
                    if self.ordered_more {
                        context.replace_root(
                            self.output,
                            &[self.path, self.map],
                            |builder, roots| {
                                let keys = builder.existing(roots.get(0).unwrap())?;
                                let map = builder.existing(roots.get(1).unwrap())?;
                                let tail = builder.cons(keys, map)?;
                                builder.select_result(tail)
                            },
                        )?;
                    }
                    self.path = self.reversed;
                    self.phase = Phase::Open;
                }
                Phase::UnionSelect => {
                    use dreamvm_term::PreparedResidentMapIterationSelection as Selection;
                    match context.select_map_iteration_run(self.map, self.path_digits, self.list)? {
                        Selection::Flat if !self.physical => {
                            self.phase = Phase::Open;
                            continue;
                        }
                        Selection::Flat => return Err(YieldingResumeFailure::BackendInvariant),
                        Selection::InvalidPath => return self.badarg(context),
                        Selection::Run(run) => {
                            let count = run
                                .base_len()
                                .checked_add(run.overlay_len())
                                .ok_or(YieldingResumeFailure::BackendInvariant)?;
                            if count == 0 || run.member() >= count {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                            self.rows
                                .try_reserve_exact(count)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.physical = true;
                            self.run = Some(run);
                            self.run_position = 0;
                            self.run_admit = 0;
                            self.phase = Phase::UnionOpen;
                        }
                    }
                }
                Phase::UnionOpen => {
                    let run = self.run.as_ref().unwrap();
                    if self.run_position == run.base_len() + run.overlay_len() {
                        if self.rows.len() > 1 {
                            // Physical insertion order can predate the exact
                            // retained-root comparator. Sort only this one
                            // complete collision node under current authority.
                            self.heap_build = self.rows.len() / 2;
                            self.heap_end = self.rows.len();
                            self.phase = Phase::Sort;
                        } else {
                            self.phase = Phase::UnionAdmit;
                        }
                        continue;
                    }
                    if self.snapshot_map.is_none() {
                        self.snapshot_map = Some(context.retain_root(self.map)?);
                    }
                    let overlay = self.run_position >= run.base_len();
                    let member = if overlay {
                        self.run_position - run.base_len()
                    } else {
                        self.run_position
                    };
                    let snapshot = context.open_map_iteration_entry(
                        self.snapshot_map.unwrap(),
                        run,
                        overlay,
                        member,
                    )?;
                    // Opening transfers this separate seat. A refused open
                    // keeps it here, rather than retaining another on retry.
                    self.snapshot_map = None;
                    self.snapshot = Some(snapshot);
                    self.phase = Phase::UnionSnapshot;
                }
                Phase::UnionSnapshot => {
                    match context.advance_map_snapshot_batch(
                        self.snapshot.unwrap(),
                        self.entries,
                        1,
                    )? {
                        YieldingMapSnapshotBatchStep::Pending { .. } => {
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        YieldingMapSnapshotBatchStep::Advanced {
                            associations: 1,
                            has_more: false,
                        } => {
                            self.snapshot = None;
                            self.phase = Phase::UnionCollect;
                        }
                        _ => return Err(YieldingResumeFailure::BackendInvariant),
                    }
                }
                Phase::UnionCollect => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.entries)? {
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            _ => return Err(YieldingResumeFailure::BackendInvariant),
                        }
                    }
                    if self.key.is_none() {
                        self.key = Some(context.retain_tuple_element(self.item.unwrap(), 0)?);
                    }
                    let hash = self.run.as_ref().unwrap().stored_hash();
                    self.rows.push(Row {
                        item: self.item.take().unwrap(),
                        key: self.key.take().unwrap(),
                        hash,
                    });
                    self.run_position += 1;
                    self.phase = Phase::UnionOpen;
                }
                Phase::UnionAdmit => {
                    let run = self.run.as_ref().unwrap();
                    if self.run_admit < self.rows.len() {
                        let index = if self.list {
                            self.rows.len() - self.run_admit - 1
                        } else {
                            self.run_admit
                        };
                        let row = self.rows[index];
                        if self.run_admit < run.member() {
                            self.item = Some(row.item);
                            self.key = Some(row.key);
                            self.clear_pair(context)?;
                        } else {
                            self.batch
                                .try_reserve(1)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.batch.push(row);
                            // A collision extends admission without spending
                            // a future grant. Only the original nominal quota
                            // contributes to the public map_next bill.
                            self.remaining = self.remaining.saturating_sub(1);
                        }
                        self.run_admit += 1;
                        continue;
                    }
                    self.union_more = run.next_path().is_some();
                    if let Some(next) = run.next_path() {
                        self.path_digits = next;
                    }
                    self.run = None;
                    self.rows.clear();
                    self.phase = if self.union_more && self.remaining != 0 {
                        Phase::UnionSelect
                    } else {
                        Phase::Tail
                    };
                }
                Phase::Open => {
                    // Flat storage has no retained hash trie. Preserve its
                    // canonical reconstruction, including large bulk maps.
                    if self.large || self.ordered {
                        self.rows
                            .try_reserve_exact(self.pair_count - self.rows.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                    }
                    if self.large {
                        self.hashes
                            .try_reserve_exact(self.pair_count - self.hashes.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                    }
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
                    let map = if self.large && self.enumeration.is_none() {
                        // A snapshot owns and releases its transferred seat at
                        // terminal advance. Keep the seed seat for the returned
                        // protocol tail. Open errors terminate this body, so the
                        // wrapper retires both seats without a retry copy.
                        context.retain_root(self.map)?
                    } else {
                        self.map
                    };
                    self.snapshot = context.open_map_snapshot(map, direction, role, order)?;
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
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        YieldingMapSnapshotBatchStep::Advanced {
                            associations,
                            has_more: true,
                        } => {
                            steps = steps.saturating_add(associations.max(1) as u32);
                        }
                        YieldingMapSnapshotBatchStep::End => {
                            if self.list && !self.large {
                                context.return_root(self.entries)?;
                                return Ok(YieldingBifStep::Complete { reductions: 0 });
                            }
                            self.phase = if self.ordered || self.large {
                                Phase::Collect
                            } else {
                                Phase::Convert
                            };
                        }
                        YieldingMapSnapshotBatchStep::Advanced {
                            associations: _,
                            has_more: false,
                        } => {
                            if self.list && !self.large {
                                context.return_root(self.entries)?;
                                return Ok(YieldingBifStep::Complete { reductions: 0 });
                            }
                            self.phase = if self.ordered || self.large {
                                Phase::Collect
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
                    let hash = if self.ordered {
                        0
                    } else {
                        context.root_hash(key)?
                    };
                    if self.rows.len() >= self.pair_count {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    self.rows.push(Row {
                        item: self.item.take().unwrap(),
                        key: self.key.take().unwrap(),
                        hash,
                    });
                    if !self.ordered {
                        self.hashes.push(hash);
                    }
                }
                Phase::Sort => {
                    if self.heap_build > 0 {
                        self.heap_build -= 1;
                        self.sift = self.heap_build;
                    } else if self.heap_end > 1 {
                        self.heap_end -= 1;
                        self.rows.swap(0, self.heap_end);
                        if !self.physical && !self.ordered {
                            self.hashes.swap(0, self.heap_end);
                        }
                        self.sift = 0;
                    } else {
                        if self.ordered {
                            self.phase = Phase::NextKey;
                        } else if self.physical {
                            self.phase = Phase::UnionAdmit;
                        } else {
                            self.path_scan = Some(dreamvm_term::SelectedMapIterationPath::new(
                                self.path_digits,
                                self.list,
                                self.rows.len(),
                            ));
                            self.phase = Phase::Path;
                        }
                        continue;
                    }
                    self.phase = Phase::SiftChild;
                }
                Phase::SiftChild => {
                    // Heap construction and extraction move only source-free
                    // IDs. Comparisons and swaps consume private slice work;
                    // the logical invocation retains its traversal invoice.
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
                            let order = self.compare_rows(left, right, context)?;
                            steps += 1;
                            if order == core::cmp::Ordering::Less {
                                self.child = right;
                            }
                        }
                        let order = self.compare_rows(self.sift, self.child, context)?;
                        steps += 1;
                        if order == core::cmp::Ordering::Less {
                            self.rows.swap(self.sift, self.child);
                            if !self.physical && !self.ordered {
                                self.hashes.swap(self.sift, self.child);
                            }
                            self.sift = self.child;
                            steps += 1;
                        } else {
                            self.phase = Phase::Sort;
                            break;
                        }
                    }
                }
                Phase::Path => match self.path_scan.as_mut().unwrap().step(&self.hashes) {
                    dreamvm_term::SelectedMapIterationPathStep::Pending => {}
                    dreamvm_term::SelectedMapIterationPathStep::Badarg => {
                        return self.badarg(context);
                    }
                    dreamvm_term::SelectedMapIterationPathStep::Ready { ordinal } => {
                        let count = self.quota.min(if self.list {
                            ordinal + 1
                        } else {
                            self.rows.len() - ordinal
                        });
                        self.remaining = self.quota - count;
                        (self.batch_start, self.batch_end) = if self.list {
                            (ordinal + 1 - count, ordinal + 1)
                        } else {
                            (ordinal, ordinal + count)
                        };
                        self.phase = Phase::Admit;
                    }
                },
                Phase::Admit => {
                    // The nominal cut may not split one full-hash collision
                    // node. Each extension is one source-free physical step.
                    if self.list
                        && self.batch_start > 0
                        && self.hashes[self.batch_start] == self.hashes[self.batch_start - 1]
                    {
                        self.batch_start -= 1;
                        continue;
                    }
                    if !self.list
                        && self.batch_end < self.rows.len()
                        && self.hashes[self.batch_end - 1] == self.hashes[self.batch_end]
                    {
                        self.batch_end += 1;
                        continue;
                    }
                    self.next_ordinal = if self.list {
                        self.batch_start.checked_sub(1)
                    } else {
                        (self.batch_end < self.rows.len()).then_some(self.batch_end)
                    };
                    if let Some(next) = self.next_ordinal {
                        self.path_scan = Some(dreamvm_term::SelectedMapIterationPath::for_ordinal(
                            next,
                            self.list,
                            self.rows.len(),
                        ));
                        self.phase = Phase::Encode;
                    } else {
                        self.phase = Phase::Tail;
                    }
                }
                Phase::Encode => match self.path_scan.as_mut().unwrap().step(&self.hashes) {
                    dreamvm_term::SelectedMapIterationPathStep::Pending => {}
                    dreamvm_term::SelectedMapIterationPathStep::Ready { .. } => {
                        self.path_digits = self
                            .path_scan
                            .as_ref()
                            .unwrap()
                            .encoded_path()
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        self.phase = Phase::Tail;
                    }
                    dreamvm_term::SelectedMapIterationPathStep::Badarg => {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                },
                Phase::Tail => {
                    if !self.list && self.has_more() {
                        let digits = self.path_digits;
                        context.replace_root(self.output, &[self.map], |builder, roots| {
                            let map = builder.existing(roots.get(0).unwrap())?;
                            let path = if digits[1] == 0 {
                                builder.unsigned_integer(digits[0])?
                            } else {
                                builder.integer_from_magnitude(false, &digits)?
                            };
                            let tail = builder.cons(path, map)?;
                            builder.select_result(tail)
                        })?;
                    }
                    // A union batch is retained in traversal order. List
                    // traversal runs backward and prepends each association;
                    // iterator tuples instead build their forward tail first.
                    (self.emit, self.emit_end) = if self.physical {
                        if self.list {
                            (0, self.batch.len() - 1)
                        } else {
                            (self.batch.len() - 1, 0)
                        }
                    } else {
                        (self.batch_end - 1, self.batch_start)
                    };
                    self.phase = Phase::Emit;
                }
                Phase::Emit => {
                    let row = if self.physical {
                        self.batch[self.emit]
                    } else {
                        self.rows[self.emit]
                    };
                    if self.item.is_none() {
                        self.item = Some(row.item);
                    }
                    if self.key.is_none() {
                        self.key = Some(row.key);
                    }
                    self.phase = if self.enumeration.is_some() {
                        Phase::Enumerate
                    } else {
                        Phase::Build
                    };
                }
                Phase::Enumerate => {
                    self.phase = Phase::Build;
                    if let Some(step) = self.consume_enumeration_unit() {
                        return Ok(step);
                    }
                }
                Phase::NextKey => {
                    if self.wanted.is_none() {
                        match context.pop_list_root(self.path)? {
                            YieldingListCell::Nil => {
                                self.phase = Phase::Finish;
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.wanted = Some(head),
                            YieldingListCell::Improper => return self.badarg(context),
                        }
                    }
                    self.emit = 0;
                    self.emit_end = self.rows.len();
                    self.phase = Phase::Scan;
                }
                Phase::Scan => {
                    if self.emit == self.emit_end {
                        return self.badarg(context);
                    }
                    let midpoint = self.emit + (self.emit_end - self.emit) / 2;
                    let row = self.rows[midpoint];
                    // The shared row sort establishes exact total key order,
                    // including Flat snapshots with atom-registry root order.
                    match context.roots_total_cmp(self.wanted.unwrap(), row.key)? {
                        core::cmp::Ordering::Less => self.emit_end = midpoint,
                        core::cmp::Ordering::Greater => self.emit = midpoint + 1,
                        core::cmp::Ordering::Equal => {
                            // Build releases its current pair. Retain separate
                            // slab seats so repeated/custom keys can reuse rows.
                            if self.item.is_none() {
                                self.item = Some(context.retain_root(row.item)?);
                            }
                            if self.key.is_none() {
                                self.key = Some(context.retain_root(row.key)?);
                            }
                            self.phase = Phase::Build;
                        }
                    }
                }
                Phase::Convert => {
                    if self.item.is_none() {
                        match context.pop_list_root(self.entries)? {
                            YieldingListCell::Nil => {
                                self.phase = Phase::Finish;
                                continue;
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
                        if self.emit == self.emit_end {
                            self.phase = Phase::Finish;
                            continue;
                        }
                        if self.physical && self.list {
                            self.emit += 1;
                        } else {
                            self.emit -= 1;
                        }
                        self.phase = Phase::Emit;
                        continue;
                    }
                    if let Some(wanted) = self.wanted.take() {
                        context.release_root(wanted)?;
                    }
                    self.phase = if self.ordered {
                        Phase::NextKey
                    } else {
                        Phase::Convert
                    };
                }
                Phase::Finish => {
                    if self.large && self.list && self.has_more() {
                        let digits = self.path_digits;
                        context.replace_root(
                            self.output,
                            &[self.map, self.output],
                            |builder, roots| {
                                let map = builder.existing(roots.get(0).unwrap())?;
                                let output = builder.existing(roots.get(1).unwrap())?;
                                let path = if digits[1] == 0 {
                                    builder.unsigned_integer(digits[0])?
                                } else {
                                    builder.integer_from_magnitude(false, &digits)?
                                };
                                let tail = builder.cons(map, output)?;
                                let result = builder.cons(path, tail)?;
                                builder.select_result(result)
                            },
                        )?;
                    }
                    context.return_root(self.output)?;
                    let reductions = if self.enumeration.is_some() {
                        self.allowance
                            .expect("the current YCF invocation has a grant")
                            .min((self.enumeration_units / 15) as u32)
                    } else {
                        self.success_reductions()
                    };
                    return Ok(YieldingBifStep::Complete { reductions });
                }
            }
        }
        Ok(YieldingBifStep::Yielded { reductions: 0 })
    }
}

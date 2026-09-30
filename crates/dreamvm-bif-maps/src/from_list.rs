//! Rooted map construction through the existing canonical map service.

use core::cmp::Ordering;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed, YieldingSemanticPurpose, YieldingSemanticResult, YieldingSemanticStep,
};

/// Build a map from a proper pair list, retaining the last exact duplicate value.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "from_list",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_from_list_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed { keys: false }))
}

/// Build a map from a proper key list and one common value.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "from_keys",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_from_keys_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed { keys: true }))
}

struct Seed {
    keys: bool,
}
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        3
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Nil,
            if self.keys {
                YieldingRootSeed::Argument(1)
            } else {
                YieldingRootSeed::Nil
            },
        ]
        .get(index)
        .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [list, result, value] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Construction {
            list: *list,
            result: *result,
            common: self.keys.then_some(*value),
            item: None,
            key: None,
            value: None,
            rows: Vec::new(),
            unique: Vec::new(),
            phase: Phase::Read,
            sorted: 1,
            low: 0,
            high: 1,
            shift: 0,
            moving: None,
            read: 0,
        }))
    }
}
#[derive(Clone, Copy)]
struct Row {
    key: YieldingRootId,
    value: YieldingRootId,
    ordinal: usize,
}
#[derive(Clone, Copy)]
enum Phase {
    Read,
    Sort,
    Shift,
    Dedup,
    Build,
    Return,
}
struct Construction {
    list: YieldingRootId,
    result: YieldingRootId,
    common: Option<YieldingRootId>,
    item: Option<YieldingRootId>,
    key: Option<YieldingRootId>,
    value: Option<YieldingRootId>,
    rows: Vec<Row>,
    unique: Vec<(YieldingRootId, YieldingRootId)>,
    phase: Phase,
    sorted: usize,
    low: usize,
    high: usize,
    shift: usize,
    moving: Option<Row>,
    read: usize,
}
impl Construction {
    fn compare(
        context: &mut YieldingResumeContext<'_>,
        left: YieldingRootId,
        right: YieldingRootId,
        reductions: &mut u32,
    ) -> Result<Option<Ordering>, YieldingResumeFailure> {
        match context.advance_semantic_pair(left, right, YieldingSemanticPurpose::TotalOrder, 64)? {
            YieldingSemanticStep::Pending { reductions: work } => {
                *reductions = reductions.saturating_add(work);
                Ok(None)
            }
            YieldingSemanticStep::Ready {
                result: YieldingSemanticResult::Ordering(order),
                reductions: work,
            } => {
                *reductions = reductions.saturating_add(work);
                Ok(Some(order))
            }
            _ => Err(YieldingResumeFailure::BackendInvariant),
        }
    }
}
impl YieldingBifContinuation for Construction {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions: u32 = 0;
        while reductions < 256 {
            reductions += 1;
            match self.phase {
                Phase::Read => {
                    self.rows
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    if self.item.is_none() {
                        match context.pop_list_root(self.list)? {
                            YieldingListCell::Nil => {
                                self.phase = Phase::Sort;
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Improper => {
                                context.raise_badarg()?;
                                return Ok(YieldingBifStep::Complete { reductions });
                            }
                        }
                    }
                    let item = self.item.unwrap();
                    // OTP erl_map.c validates the full list before constructing
                    // either result. from_keys retains each authored key directly.
                    if self.common.is_none() && context.tuple_arity(item)? != Some(2) {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions });
                    }
                    if self.key.is_none() {
                        self.key = Some(if self.common.is_some() {
                            context.retain_root(item)?
                        } else {
                            context.retain_tuple_element(item, 0)?
                        });
                    }
                    if self.value.is_none() {
                        self.value = Some(if let Some(common) = self.common {
                            context.retain_root(common)?
                        } else {
                            context.retain_tuple_element(item, 1)?
                        });
                    }
                    context.release_root(item)?;
                    self.item = None;
                    self.rows.push(Row {
                        key: self.key.take().unwrap(),
                        value: self.value.take().unwrap(),
                        ordinal: self.rows.len(),
                    });
                }
                Phase::Sort => {
                    if self.sorted >= self.rows.len() {
                        self.unique
                            .try_reserve_exact(self.rows.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.phase = Phase::Dedup;
                        continue;
                    }
                    if self.low == self.high {
                        self.moving = Some(self.rows[self.sorted]);
                        self.shift = self.sorted;
                        self.phase = Phase::Shift;
                        continue;
                    }
                    let mid = self.low + (self.high - self.low) / 2;
                    let Some(order) = Self::compare(
                        context,
                        self.rows[self.sorted].key,
                        self.rows[mid].key,
                        &mut reductions,
                    )?
                    else {
                        return Ok(YieldingBifStep::Yielded { reductions });
                    };
                    // Equal keys insert after earlier source ordinals.
                    if order == Ordering::Less {
                        self.high = mid;
                    } else {
                        self.low = mid + 1;
                    }
                }
                Phase::Shift => {
                    if self.shift > self.low {
                        self.rows[self.shift] = self.rows[self.shift - 1];
                        self.shift -= 1;
                    } else {
                        self.rows[self.low] = self.moving.take().unwrap();
                        self.sorted += 1;
                        self.low = 0;
                        self.high = self.sorted;
                        self.phase = Phase::Sort;
                    }
                }
                Phase::Dedup => {
                    if self.read == self.rows.len() {
                        self.phase = Phase::Build;
                        continue;
                    }
                    let row = self.rows[self.read];
                    if let Some(&(key, value)) = self.unique.last() {
                        let Some(order) = Self::compare(context, key, row.key, &mut reductions)?
                        else {
                            return Ok(YieldingBifStep::Yielded { reductions });
                        };
                        match order {
                            Ordering::Equal => {
                                debug_assert!(self.rows[self.read - 1].ordinal < row.ordinal);
                                context.release_root(key)?;
                                context.release_root(value)?;
                                *self.unique.last_mut().unwrap() = (row.key, row.value);
                            }
                            Ordering::Less => self.unique.push((row.key, row.value)),
                            Ordering::Greater => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    } else {
                        self.unique.push((row.key, row.value));
                    }
                    self.read += 1;
                }
                Phase::Build => {
                    // Qualification and its live pair seats survive refusal.
                    // The destination skips graph comparison and consumes once.
                    context.replace_root_with_ordered_canonical_map(self.result, &self.unique)?;
                    self.unique.clear();
                    self.rows.clear();
                    self.phase = Phase::Return;
                }
                Phase::Return => {
                    context.return_root(self.result)?;
                    return Ok(YieldingBifStep::Complete { reductions });
                }
            }
        }
        Ok(YieldingBifStep::Yielded { reductions })
    }
}

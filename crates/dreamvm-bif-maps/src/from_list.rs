//! Rooted map construction through the existing canonical map service.

use core::cmp::Ordering;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotDirection, YieldingMapSnapshotId, YieldingMapSnapshotOrder,
    YieldingMapSnapshotRole, YieldingMapSnapshotStep, YieldingResumeContext, YieldingResumeFailure,
    YieldingRootId, YieldingRootSeed, YieldingSemanticPurpose, YieldingSemanticResult,
    YieldingSemanticStep,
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
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
        purpose: Purpose::Pairs,
    }))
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
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
        purpose: Purpose::Keys,
    }))
}

/// Merge two maps, retaining the second map's value for each shared exact key.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "merge",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_merge_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let reused = args.with_term_ref_pair(0, 1, |first, second| {
        let dreamvm_term::LexicalTermClass::Map { pairs: first_size } = first.class()? else {
            return Ok(None);
        };
        let dreamvm_term::LexicalTermClass::Map { pairs: second_size } = second.class()? else {
            return Ok(None);
        };
        let same = first.same_tagged_word(second)?;
        Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(if same || second_size == 0 {
            Some(0)
        } else if first_size == 0 {
            Some(1)
        } else {
            None
        })
    });
    if let Ok(Ok(Some(argument))) = reused {
        return call
            .return_argument(args, argument)
            .expect("return qualified merge operand");
    }
    // The existing continuation owns ordered badmap and projection failures.
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
        purpose: Purpose::Merge,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Pairs,
    Keys,
    Merge,
}
struct Seed {
    purpose: Purpose,
}
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        if self.purpose == Purpose::Merge { 4 } else { 3 }
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        let seeds = match self.purpose {
            Purpose::Merge => [
                YieldingRootSeed::Nil,
                YieldingRootSeed::Nil,
                YieldingRootSeed::Argument(0),
                YieldingRootSeed::Argument(1),
            ],
            Purpose::Keys => [
                YieldingRootSeed::Argument(0),
                YieldingRootSeed::Nil,
                YieldingRootSeed::Argument(1),
                YieldingRootSeed::Nil,
            ],
            Purpose::Pairs => [
                YieldingRootSeed::Argument(0),
                YieldingRootSeed::Nil,
                YieldingRootSeed::Nil,
                YieldingRootSeed::Nil,
            ],
        };
        (index < self.root_seed_count()).then(|| seeds[index])
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let (list, result, common, maps) = match (self.purpose, roots) {
            (Purpose::Merge, [list, result, first, second]) => {
                (*list, *result, None, Some([*first, *second]))
            }
            (Purpose::Keys, [list, result, value]) => (*list, *result, Some(*value), None),
            (Purpose::Pairs, [list, result, _]) => (*list, *result, None, None),
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Construction {
            list,
            result,
            common,
            maps,
            next_map: 0,
            snapshot: None,
            item: None,
            key: None,
            value: None,
            rows: Vec::new(),
            unique: Vec::new(),
            phase: if maps.is_some() {
                Phase::ValidateMerge
            } else {
                Phase::Read
            },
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
    ValidateMerge,
    OpenMerge,
    Snapshot,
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
    maps: Option<[YieldingRootId; 2]>,
    next_map: usize,
    snapshot: Option<YieldingMapSnapshotId>,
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
                Phase::ValidateMerge => {
                    // OTP erl_map.c::maps_merge_2 reports the first non-map
                    // operand before admitting either map snapshot.
                    for map in self.maps.unwrap() {
                        if !matches!(
                            context.etf_term_class(map)?,
                            dreamvm_term::LexicalTermClass::Map { .. }
                        ) {
                            context.raise_error(&[map], |builder, roots| {
                                let badmap = builder.atom(erly_symbols::Atom::known("badmap"))?;
                                let operand = builder.existing(roots.get(0).ok_or(
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                )?)?;
                                let reason = builder.tuple(&[badmap, operand])?;
                                builder.select_result(reason)
                            })?;
                            return Ok(YieldingBifStep::Complete { reductions });
                        }
                    }
                    self.phase = Phase::OpenMerge;
                }
                Phase::OpenMerge => {
                    self.snapshot = context.open_map_snapshot(
                        self.maps.unwrap()[self.next_map],
                        YieldingMapSnapshotDirection::Reverse,
                        YieldingMapSnapshotRole::Association,
                        YieldingMapSnapshotOrder::Representation,
                    )?;
                    if self.snapshot.is_none() {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    self.next_map += 1;
                    self.phase = Phase::Snapshot;
                }
                Phase::Snapshot => {
                    match context.advance_map_snapshot(self.snapshot.unwrap(), self.list)? {
                        YieldingMapSnapshotStep::Pending { reductions: work } => {
                            return Ok(YieldingBifStep::Yielded {
                                reductions: reductions
                                    .saturating_add(u32::try_from(work).unwrap_or(u32::MAX)),
                            });
                        }
                        YieldingMapSnapshotStep::Advanced { has_more: true } => {
                            reductions = reductions.saturating_add(4);
                            self.phase = Phase::Read;
                        }
                        YieldingMapSnapshotStep::End
                        | YieldingMapSnapshotStep::Advanced { has_more: false } => {
                            self.snapshot = None;
                            self.phase = Phase::Read;
                        }
                    }
                }
                Phase::Read => {
                    self.rows
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    if self.item.is_none() {
                        match context.pop_list_root(self.list)? {
                            YieldingListCell::Nil => {
                                self.phase = if self.snapshot.is_some() {
                                    Phase::Snapshot
                                } else if self.maps.is_some() && self.next_map < 2 {
                                    Phase::OpenMerge
                                } else {
                                    Phase::Sort
                                };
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

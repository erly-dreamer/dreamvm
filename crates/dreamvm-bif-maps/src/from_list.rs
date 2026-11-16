//! Rooted map construction through the existing canonical map service.

use core::cmp::Ordering;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingFlatMergeStep, YieldingListCell, YieldingMapSnapshotDirection, YieldingMapSnapshotId,
    YieldingMapSnapshotOrder, YieldingMapSnapshotRole, YieldingMapSnapshotStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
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
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_from_list_1(call, args) {
        return outcome;
    }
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
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_from_keys_2(call, args) {
        return outcome;
    }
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
    if let Some(outcome) = try_fast_merge_2(call, args) {
        return outcome;
    }
    // The existing continuation owns ordered badmap and projection failures.
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed {
        purpose: Purpose::Merge,
    }))
}

const FROM_LIST_FAST_MAX_PAIRS: usize = 64;

struct WordPairsMapSource<'a> {
    pairs: &'a [(dreamvm_term::ExecutionWord, dreamvm_term::ExecutionWord)],
    index: usize,
    emitting_value: bool,
    started: bool,
}

impl dreamvm_term::YoungBuildSource for WordPairsMapSource<'_> {
    fn next(
        &mut self,
        _depth: u32,
    ) -> Result<dreamvm_term::YoungBuildEvent<'_>, dreamvm_term::YoungAllocError> {
        if !self.started {
            self.started = true;
            return Ok(dreamvm_term::YoungBuildEvent::Map(self.pairs.len()));
        }
        if self.index < self.pairs.len() {
            if !self.emitting_value {
                self.emitting_value = true;
                return Ok(dreamvm_term::YoungBuildEvent::Word(
                    self.pairs[self.index].0,
                ));
            }
            let val = self.pairs[self.index].1;
            self.emitting_value = false;
            self.index += 1;
            return Ok(dreamvm_term::YoungBuildEvent::Word(val));
        }
        Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm.into())
    }
}

fn dedupe_immediate_pairs_keep_last(
    pairs: &mut [(dreamvm_term::ExecutionWord, dreamvm_term::ExecutionWord)],
    count: usize,
) -> usize {
    let mut keep = [true; FROM_LIST_FAST_MAX_PAIRS];
    for later in (1..count).rev() {
        if !keep[later] {
            continue;
        }
        let key = pairs[later].0;
        for earlier in 0..later {
            if keep[earlier] && pairs[earlier].0 == key {
                keep[earlier] = false;
            }
        }
    }
    let mut out = 0usize;
    for index in 0..count {
        if keep[index] {
            pairs[out] = pairs[index];
            out += 1;
        }
    }
    out
}

struct FromListYoungWriter {
    reductions_remaining: u32,
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for FromListYoungWriter {
    fn write(
        &mut self,
        ctx: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        use dreamvm_bif_traits::NativeYoungCursorOutcome;

        let mut pairs = [(ctx.nil, ctx.nil); FROM_LIST_FAST_MAX_PAIRS];
        let mut count = 0usize;
        let mut all_immediate_keys = true;
        let mut cur = ctx.args[0];

        while let Some((head, tail)) = ctx.cursor.cons_fields(cur)? {
            if count == FROM_LIST_FAST_MAX_PAIRS {
                return Ok(NativeYoungCursorOutcome::Fallback);
            }
            let arity = ctx
                .cursor
                .with_term_ref(head, |term| term.tuple_arity())?
                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            if arity != Some(2) {
                return Ok(NativeYoungCursorOutcome::Fallback);
            }
            let Some(key) = ctx.cursor.tuple_field(head, 0)? else {
                return Ok(NativeYoungCursorOutcome::Fallback);
            };
            let Some(val) = ctx.cursor.tuple_field(head, 1)? else {
                return Ok(NativeYoungCursorOutcome::Fallback);
            };
            if !ctx.is_immediate_exact_key(key) {
                all_immediate_keys = false;
            }
            pairs[count] = (key, val);
            count += 1;
            cur = tail;
        }

        if cur != ctx.nil {
            return Ok(NativeYoungCursorOutcome::Fallback);
        }
        if count > 1 && !all_immediate_keys {
            return Ok(NativeYoungCursorOutcome::Fallback);
        }
        if count == 0 {
            let extra = otp_build_reductions(0).saturating_sub(1);
            if extra > self.reductions_remaining {
                return Ok(NativeYoungCursorOutcome::Fallback);
            }
            let empty = ctx.empty_map()?;
            return Ok(NativeYoungCursorOutcome::Return {
                word: empty,
                extra_reductions: extra,
            });
        }
        let unique_len = if count > 1 {
            dedupe_immediate_pairs_keep_last(&mut pairs, count)
        } else {
            1
        };
        let extra = otp_build_reductions(unique_len).saturating_sub(1);
        if extra > self.reductions_remaining {
            return Ok(NativeYoungCursorOutcome::Fallback);
        }
        let word = ctx.cursor.build_from_source(&mut WordPairsMapSource {
            pairs: &pairs[..unique_len],
            index: 0,
            emitting_value: false,
            started: false,
        })?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: extra,
        })
    }

    fn into_fallback(self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        dreamvm_bif_traits::NativeYoungCursorFallback::Yielding(YieldingBifStart::new(Seed {
            purpose: Purpose::Pairs,
        }))
    }
}

struct FromKeysYoungWriter {
    reductions_remaining: u32,
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for FromKeysYoungWriter {
    fn write(
        &mut self,
        ctx: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        use dreamvm_bif_traits::NativeYoungCursorOutcome;

        let common = ctx.args[1];
        let mut pairs = [(ctx.nil, common); FROM_LIST_FAST_MAX_PAIRS];
        let mut count = 0usize;
        let mut all_immediate_keys = true;
        let mut cur = ctx.args[0];

        while let Some((key, tail)) = ctx.cursor.cons_fields(cur)? {
            if count == FROM_LIST_FAST_MAX_PAIRS {
                return Ok(NativeYoungCursorOutcome::Fallback);
            }
            if !ctx.is_immediate_exact_key(key) {
                all_immediate_keys = false;
            }
            pairs[count].0 = key;
            count += 1;
            cur = tail;
        }

        if cur != ctx.nil {
            return Ok(NativeYoungCursorOutcome::Fallback);
        }
        if count > 1 && !all_immediate_keys {
            return Ok(NativeYoungCursorOutcome::Fallback);
        }
        if count == 0 {
            let extra = otp_build_reductions(0).saturating_sub(1);
            if extra > self.reductions_remaining {
                return Ok(NativeYoungCursorOutcome::Fallback);
            }
            let empty = ctx.empty_map()?;
            return Ok(NativeYoungCursorOutcome::Return {
                word: empty,
                extra_reductions: extra,
            });
        }
        let unique_len = if count > 1 {
            dedupe_immediate_pairs_keep_last(&mut pairs, count)
        } else {
            1
        };
        let extra = otp_build_reductions(unique_len).saturating_sub(1);
        if extra > self.reductions_remaining {
            return Ok(NativeYoungCursorOutcome::Fallback);
        }
        let word = ctx.cursor.build_from_source(&mut WordPairsMapSource {
            pairs: &pairs[..unique_len],
            index: 0,
            emitting_value: false,
            started: false,
        })?;
        Ok(NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: extra,
        })
    }

    fn into_fallback(self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        dreamvm_bif_traits::NativeYoungCursorFallback::Yielding(YieldingBifStart::new(Seed {
            purpose: Purpose::Keys,
        }))
    }
}

struct MergeYoungWriter {
    prepared: Option<(
        [dreamvm_term::ExecutionWord; 32],
        [dreamvm_term::ExecutionWord; 32],
        usize,
    )>,
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for MergeYoungWriter {
    fn prepare(&mut self, prep: &mut dreamvm_bif_traits::NativeYoungCursorPrepare<'_>) -> bool {
        let mut keys = [prep.nil; 32];
        let mut values = [prep.nil; 32];
        let Some(count) = (prep.flat_map_entries)(prep.args[1], &mut keys, &mut values) else {
            return false;
        };
        if count == 0 || count > 32 {
            return false;
        }
        // When `left` is a flat map whose immediate keys are all overwritten
        // by `right`, OTP returns `right` by identity (and when both key sets
        // match, shares a literal keys tuple via `FlatMergeReuse`). Fall back
        // so that path handles identity and literal key sharing.
        let mut left_keys = [prep.nil; 32];
        let mut left_values = [prep.nil; 32];
        if let Some(left_count) =
            (prep.flat_map_entries)(prep.args[0], &mut left_keys, &mut left_values)
            && left_count <= count
            && left_keys[..left_count]
                .iter()
                .all(|key| keys[..count].contains(key))
        {
            return false;
        }
        self.prepared = Some((keys, values, count));
        true
    }

    fn write(
        &mut self,
        ctx: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        use dreamvm_bif_traits::NativeYoungCursorOutcome;
        use dreamvm_term::RegionSetInlineMapUpdate;

        let Some((keys, values, count)) = self.prepared.as_ref() else {
            return Ok(NativeYoungCursorOutcome::Fallback);
        };
        let mut pairs = [(ctx.nil, ctx.nil); 32];
        for i in 0..*count {
            pairs[i] = (keys[i], values[i]);
        }
        match ctx.cursor.update_map(false, ctx.args[0], &pairs[..*count]) {
            Ok(RegionSetInlineMapUpdate::Updated { word }) => {
                Ok(NativeYoungCursorOutcome::Return {
                    word,
                    extra_reductions: 0,
                })
            }
            Ok(RegionSetInlineMapUpdate::ExactKeyAbsent) => Ok(NativeYoungCursorOutcome::Fallback),
            Err(dreamvm_term::YoungAllocError::Rejected(_)) => {
                Ok(NativeYoungCursorOutcome::Fallback)
            }
            Err(other) => Err(other),
        }
    }

    fn into_fallback(self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        dreamvm_bif_traits::NativeYoungCursorFallback::Yielding(YieldingBifStart::new(Seed {
            purpose: Purpose::Merge,
        }))
    }
}

fn try_fast_from_list_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<NativeOutcome<'call>> {
    use dreamvm_bif_traits::{NativePinned, RegionSetListVisit, TermRefListItem};

    let rem = call.reductions_remaining();
    if let Ok(Some(outcome)) = call.try_return_young_cursor(args, || {
        Box::new(FromListYoungWriter {
            reductions_remaining: rem,
        })
    }) {
        return Some(outcome);
    }

    let mut entries: Vec<(erly_symbols::Atom, usize, usize)> = Vec::new();
    let mut pins: Vec<NativePinned<'call>> = Vec::new();
    let mut rejected = false;

    let visit = args
        .with_term_ref(0, |list| {
            list.visit_list(FROM_LIST_FAST_MAX_PAIRS, |item| match item {
                TermRefListItem::Element(entry) => {
                    let ok = entry
                        .with_tuple(|tuple| {
                            if tuple.arity() != 2 {
                                return Ok(false);
                            }
                            let Some(atom) = tuple.with_element(0, |key| key.as_atom())?? else {
                                return Ok(false);
                            };
                            let Ok(pinned) = tuple.with_element(1, |value| call.pin(value))? else {
                                return Ok(false);
                            };
                            if entries.try_reserve(1).is_err() || pins.try_reserve(1).is_err() {
                                return Ok(false);
                            }
                            let ordinal = pins.len();
                            pins.push(pinned);
                            entries.push((atom, ordinal, ordinal));
                            Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(true)
                        })
                        .ok()
                        .flatten()
                        .and_then(Result::ok)
                        .unwrap_or(false);
                    if !ok {
                        rejected = true;
                    }
                    ok
                }
                TermRefListItem::ImproperTail(_) => {
                    rejected = true;
                    false
                }
            })
        })
        .ok()?
        .ok()?;

    if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return None;
    }
    if entries.is_empty() {
        let extra = otp_build_reductions(0).saturating_sub(1);
        if extra > call.reductions_remaining() {
            return None;
        }
        let outcome = call
            .return_built(args, &[], |builder| {
                let empty = builder.ordered_atom_map(&[])?;
                builder.select(empty)
            })
            .ok()?;
        if extra > 0 {
            call.charge_extra_reductions(extra);
        }
        return Some(outcome);
    }

    // Sort ascending by Atom::Ord, breaking ties with descending ordinal so
    // dedup retains the last duplicate entry per OTP semantics.
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.2.cmp(&left.2)));
    entries.dedup_by(|left, right| left.0 == right.0);

    let extra = otp_build_reductions(entries.len()).saturating_sub(1);
    if extra > call.reductions_remaining() {
        return None;
    }

    let outcome = call
        .return_built_with_pins(args, &[], &pins, move |builder| {
            let mut pairs = Vec::new();
            pairs
                .try_reserve_exact(entries.len())
                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
            for (atom, pin_index, _) in &entries {
                pairs.push((atom.clone(), builder.pinned(*pin_index)?));
            }
            let map = builder.ordered_atom_map(&pairs)?;
            builder.select(map)
        })
        .ok()?;
    if extra > 0 {
        call.charge_extra_reductions(extra);
    }
    Some(outcome)
}

fn try_fast_from_keys_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<NativeOutcome<'call>> {
    use dreamvm_bif_traits::{RegionSetListVisit, TermRefListItem};

    let rem = call.reductions_remaining();
    if let Ok(Some(outcome)) = call.try_return_young_cursor(args, || {
        Box::new(FromKeysYoungWriter {
            reductions_remaining: rem,
        })
    }) {
        return Some(outcome);
    }

    let mut keys: Vec<erly_symbols::Atom> = Vec::new();
    let mut rejected = false;

    let visit = args
        .with_term_ref(0, |list| {
            list.visit_list(FROM_LIST_FAST_MAX_PAIRS, |item| match item {
                TermRefListItem::Element(key) => {
                    if let Ok(Some(atom)) = key.as_atom()
                        && keys.try_reserve(1).is_ok()
                    {
                        keys.push(atom);
                        true
                    } else {
                        rejected = true;
                        false
                    }
                }
                TermRefListItem::ImproperTail(_) => {
                    rejected = true;
                    false
                }
            })
        })
        .ok()?
        .ok()?;

    if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return None;
    }

    keys.sort_unstable();
    keys.dedup();

    let extra = otp_build_reductions(keys.len()).saturating_sub(1);
    if extra > call.reductions_remaining() {
        return None;
    }

    let outcome = call
        .return_built(args, &[1], move |builder| {
            let mut pairs = Vec::new();
            pairs
                .try_reserve_exact(keys.len())
                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
            if !keys.is_empty() {
                let common = builder.argument(0)?;
                for atom in &keys {
                    pairs.push((atom.clone(), common));
                }
            }
            let map = builder.ordered_atom_map(&pairs)?;
            builder.select(map)
        })
        .ok()?;
    if extra > 0 {
        call.charge_extra_reductions(extra);
    }
    Some(outcome)
}

fn try_fast_merge_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<NativeOutcome<'call>> {
    const FLATMAP_LIMIT: usize = 32;
    if call.supports_young_cursor() {
        let eligible = args
            .with_term_ref_pair(0, 1, |first, second| {
                let dreamvm_term::LexicalTermClass::Map { .. } = first.class()? else {
                    return Ok(false);
                };
                let dreamvm_term::LexicalTermClass::Map { pairs: second_size } = second.class()?
                else {
                    return Ok(false);
                };
                Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(
                    second_size > 0 && second_size <= FLATMAP_LIMIT,
                )
            })
            .ok()?
            .ok()?;
        if !eligible {
            return None;
        }
        if let Ok(Some(outcome)) =
            call.try_return_young_cursor(args, || Box::new(MergeYoungWriter { prepared: None }))
        {
            return Some(outcome);
        }
    }
    let mut entries: Vec<(erly_symbols::Atom, usize, usize)> = Vec::new();
    let mut pins: Vec<dreamvm_bif_traits::NativePinned<'call>> = Vec::new();

    let mut first_count = 0usize;
    let mut second_count = 0usize;

    let ok = args
        .with_term_ref_pair(0, 1, |first, second| {
            let dreamvm_term::LexicalTermClass::Map { pairs: first_size } = first.class()? else {
                return Ok(false);
            };
            let dreamvm_term::LexicalTermClass::Map { pairs: second_size } = second.class()? else {
                return Ok(false);
            };
            if first_size > FLATMAP_LIMIT || second_size > FLATMAP_LIMIT {
                return Ok(false);
            }
            first_count = first_size;
            second_count = second_size;
            let total = first_size + second_size;
            if entries.try_reserve_exact(total).is_err() || pins.try_reserve_exact(total).is_err() {
                return Ok(false);
            }
            let mut failed = false;
            let v1 = first.visit_map_entries(|key, value| {
                let Ok(Some(atom)) = key.as_atom() else {
                    failed = true;
                    return false;
                };
                let Ok(pinned) = call.pin(value) else {
                    failed = true;
                    return false;
                };
                let ordinal = pins.len();
                pins.push(pinned);
                entries.push((atom, ordinal, ordinal));
                true
            })?;
            if failed || v1 != Some(first_size) {
                return Ok(false);
            }
            let v2 = second.visit_map_entries(|key, value| {
                let Ok(Some(atom)) = key.as_atom() else {
                    failed = true;
                    return false;
                };
                let Ok(pinned) = call.pin(value) else {
                    failed = true;
                    return false;
                };
                let ordinal = pins.len();
                pins.push(pinned);
                entries.push((atom, ordinal, ordinal));
                true
            })?;
            Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(
                !failed && v2 == Some(second_size),
            )
        })
        .ok()?
        .ok()?;

    if !ok {
        return None;
    }

    if first_count <= second_count {
        let (left_entries, right_entries) = entries.split_at_mut(first_count);
        right_entries.sort_by(|left, right| left.0.cmp(&right.0));
        if left_entries.iter().all(|(atom, _, _)| {
            right_entries
                .binary_search_by(|probe| probe.0.cmp(atom))
                .is_ok()
        }) {
            if first_count == second_count {
                // Identical flatmap key sets let the continuation's
                // `FlatMergeReuse` share a literal keys tuple with `Right`.
                return None;
            }
            drop(pins);
            return call.return_argument(args, 1).ok();
        }
    }

    // Sort ascending by Atom::Ord, breaking ties with descending ordinal so
    // entries from the right map (higher ordinal) win on duplicate keys.
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.2.cmp(&left.2)));
    entries.dedup_by(|left, right| left.0 == right.0);

    call.return_built_with_pins(args, &[], &pins, move |builder| {
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(entries.len())
            .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
        for (atom, pin_index, _) in &entries {
            pairs.push((atom.clone(), builder.pinned(*pin_index)?));
        }
        let map = builder.ordered_atom_map(&pairs)?;
        builder.select(map)
    })
    .ok()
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
            hashes: Vec::new(),
            phase: if maps.is_some() {
                Phase::ValidateMerge
            } else {
                Phase::Read
            },
            scratch: Vec::new(),
            width: 1,
            run_start: 0,
            left: 0,
            left_end: 0,
            right: 0,
            right_end: 0,
            read: 0,
            read_count: 0,
            total_billed: 0,
            pair_count: 0,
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
    FlatMergeReuse,
    OpenMerge,
    Snapshot,
    Read,
    Sort,
    Merge,
    Dedup,
    Hash,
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
    hashes: Vec<u64>,
    phase: Phase,
    scratch: Vec<Row>,
    width: usize,
    run_start: usize,
    left: usize,
    left_end: usize,
    right: usize,
    right_end: usize,
    read: usize,
    read_count: usize,
    total_billed: u32,
    pair_count: usize,
}
/// Steps one slice may take. A slice that bills nothing still costs the
/// scheduler a reduction, so a slice is long enough that those stay a small
/// part of what OTP bills.
const WORK_PER_SLICE: u32 = 1024;
const LARGE_WORK_PER_SLICE: u32 = 8192;

/// What OTP 29.0.5 bills `maps:from_list/1` and `maps:from_keys/2` for `pairs`
/// associations: a flat two up to the flatmap limit of 32, then the yield
/// points of its generated hash-array build, which measure at
/// `pairs * (0.3 + 0.036 * log2(pairs))` from 33 to 80,000 associations.
fn otp_build_reductions(pairs: usize) -> u32 {
    const FLATMAP_LIMIT: usize = 32;
    if pairs <= FLATMAP_LIMIT {
        return 2;
    }
    let log2 = u64::from(pairs.ilog2());
    let thousandths = 300 + 36 * log2;
    u32::try_from(pairs as u64 * thousandths / 1000).unwrap_or(u32::MAX)
}

impl YieldingBifContinuation for Construction {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // `work` bounds the slice; `billed` is what OTP charges the call.
        // Sorting and merging are not billed again.
        let mut work: u32 = 0;
        let mut billed: u32 = 0;
        while work
            < if self.rows.len() > 1024 || self.pair_count > 1024 {
                LARGE_WORK_PER_SLICE
            } else {
                WORK_PER_SLICE
            }
        {
            work += 1;
            match self.phase {
                Phase::ValidateMerge => {
                    // OTP erl_map.c::maps_merge_2 reports the first non-map
                    // operand before admitting either map snapshot.
                    let mut sizes = [0; 2];
                    for (index, map) in self.maps.unwrap().into_iter().enumerate() {
                        if let dreamvm_term::LexicalTermClass::Map { pairs } =
                            context.etf_term_class(map)?
                        {
                            sizes[index] = pairs;
                        } else {
                            context.raise_error(&[map], |builder, roots| {
                                let badmap = builder.atom(erly_symbols::Atom::known("badmap"))?;
                                let operand = builder.existing(roots.get(0).ok_or(
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                )?)?;
                                let reason = builder.tuple(&[badmap, operand])?;
                                builder.select_result(reason)
                            })?;
                            return Ok(YieldingBifStep::Complete { reductions: billed });
                        }
                    }
                    self.phase = if sizes[0] != 0 && sizes[0] <= sizes[1] && sizes[1] <= 32 {
                        Phase::FlatMergeReuse
                    } else {
                        Phase::OpenMerge
                    };
                }
                Phase::FlatMergeReuse => {
                    let maps = self.maps.unwrap();
                    match context.flat_map_merge_reuse(maps)? {
                        YieldingFlatMergeStep::Pending => {
                            return Ok(YieldingBifStep::Yielded { reductions: billed });
                        }
                        YieldingFlatMergeStep::NotReusable => self.phase = Phase::OpenMerge,
                        YieldingFlatMergeStep::Reused => {
                            context.return_root(maps[1])?;
                            return Ok(YieldingBifStep::Complete { reductions: billed });
                        }
                    }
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
                        YieldingMapSnapshotStep::Pending { .. } => {
                            return Ok(YieldingBifStep::Yielded { reductions: billed });
                        }
                        YieldingMapSnapshotStep::Advanced { has_more: true } => {
                            work = work.saturating_add(4);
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
                    if self.item.is_none() {
                        match context.pop_list_root(self.list)? {
                            YieldingListCell::Nil => {
                                self.phase = if self.snapshot.is_some() {
                                    Phase::Snapshot
                                } else if self.maps.is_some() && self.next_map < 2 {
                                    Phase::OpenMerge
                                } else {
                                    self.pair_count = self.rows.len();
                                    if self.maps.is_none() {
                                        let target_reductions =
                                            otp_build_reductions(self.pair_count);
                                        let remaining =
                                            target_reductions.saturating_sub(self.total_billed);
                                        billed = billed.saturating_add(remaining);
                                        self.total_billed = target_reductions;
                                    }
                                    Phase::Sort
                                };
                                continue;
                            }
                            YieldingListCell::Cons { head } => self.item = Some(head),
                            YieldingListCell::Improper => {
                                context.raise_badarg()?;
                                return Ok(YieldingBifStep::Complete { reductions: billed });
                            }
                        }
                    }
                    self.rows
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let item = self.item.unwrap();
                    // OTP erl_map.c validates the full list before constructing
                    // either result. from_keys retains each authored key directly.
                    if self.common.is_none() && context.tuple_arity(item)? != Some(2) {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions: billed });
                    }
                    if self.key.is_none() {
                        self.key = Some(if self.common.is_some() {
                            item
                        } else {
                            context.retain_tuple_element(item, 0)?
                        });
                    }
                    if self.value.is_none() {
                        self.value = Some(if let Some(common) = self.common {
                            common
                        } else {
                            context.retain_tuple_element(item, 1)?
                        });
                    }
                    if self.common.is_none() {
                        context.release_root(item)?;
                    }
                    self.item = None;
                    self.rows.push(Row {
                        key: self.key.take().unwrap(),
                        value: self.value.take().unwrap(),
                        ordinal: self.rows.len(),
                    });
                    if self.maps.is_some() {
                        billed = billed.saturating_add(1);
                    } else {
                        self.read_count += 1;
                        if self.rows.len() > 1024 && self.read_count.is_multiple_of(4) {
                            let target_reductions = otp_build_reductions(self.rows.len());
                            if self.total_billed < target_reductions {
                                billed = billed.saturating_add(1);
                                self.total_billed = self.total_billed.saturating_add(1);
                            }
                        }
                    }
                }
                Phase::Sort => {
                    if self.width >= self.rows.len() {
                        self.unique
                            .try_reserve_exact(self.rows.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.phase = Phase::Dedup;
                        continue;
                    }
                    // Admit the entire destination before moving any row. Both
                    // buffers contain only coordinates into the original slab.
                    if self.scratch.capacity() < self.rows.len() {
                        self.scratch
                            .try_reserve_exact(self.rows.len() - self.scratch.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                    }
                    if self.run_start == self.rows.len() {
                        core::mem::swap(&mut self.rows, &mut self.scratch);
                        self.scratch.clear();
                        self.width = self.width.saturating_mul(2).min(self.rows.len());
                        self.run_start = 0;
                        continue;
                    }
                    self.left = self.run_start;
                    self.left_end = self
                        .run_start
                        .saturating_add(self.width)
                        .min(self.rows.len());
                    self.right = self.left_end;
                    self.right_end = self.right.saturating_add(self.width).min(self.rows.len());
                    self.phase = Phase::Merge;
                }
                Phase::Merge => {
                    if self.left == self.left_end && self.right == self.right_end {
                        self.run_start = self.right_end;
                        self.phase = Phase::Sort;
                        continue;
                    }
                    let take_left = if self.right == self.right_end {
                        true
                    } else if self.left == self.left_end {
                        false
                    } else {
                        let order = context
                            .roots_total_cmp(self.rows[self.left].key, self.rows[self.right].key)?;
                        // Stable equality preserves source ordinal order, so
                        // adjacent deduplication still selects the last value.
                        order != Ordering::Greater
                    };
                    let row = if take_left {
                        let row = self.rows[self.left];
                        self.left += 1;
                        row
                    } else {
                        let row = self.rows[self.right];
                        self.right += 1;
                        row
                    };
                    self.scratch.push(row);
                }
                Phase::Dedup => {
                    if self.read == self.rows.len() {
                        // Build reads only `unique`; drop the sorted buffers
                        // before destination admission, including across retries.
                        self.rows = Vec::new();
                        self.scratch = Vec::new();
                        self.phase = if self.unique.len() > 32 {
                            Phase::Hash
                        } else {
                            Phase::Build
                        };
                        continue;
                    }
                    let row = self.rows[self.read];
                    if let Some(&(key, value)) = self.unique.last() {
                        let order = context.roots_total_cmp(key, row.key)?;
                        match order {
                            Ordering::Equal => {
                                debug_assert!(self.rows[self.read - 1].ordinal < row.ordinal);
                                context.release_root(key)?;
                                if self.common.is_none() {
                                    context.release_root(value)?;
                                }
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
                Phase::Hash => {
                    if self.hashes.capacity() < self.unique.len() {
                        self.hashes
                            .try_reserve_exact(self.unique.len() - self.hashes.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                    }
                    if self.hashes.len() == self.unique.len() {
                        self.phase = Phase::Build;
                        continue;
                    }
                    let hash = context.root_hash(self.unique[self.hashes.len()].0)?;
                    self.hashes.push(hash);
                }
                Phase::Build => {
                    // Qualification and its live pair seats survive refusal.
                    // The destination skips graph comparison and consumes once.
                    context.replace_root_with_ordered_canonical_map(
                        self.result,
                        &self.unique,
                        &self.hashes,
                    )?;
                    self.unique.clear();
                    self.phase = Phase::Return;
                }
                Phase::Return => {
                    context.return_root(self.result)?;
                    return Ok(YieldingBifStep::Complete { reductions: billed });
                }
            }
        }
        Ok(YieldingBifStep::Yielded { reductions: billed })
    }
}

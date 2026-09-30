//! Rooted association-list admission into the existing canonical map service.

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotId, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};

/// Build a map from a proper list of key-value pairs, keeping the last value
/// for each exact duplicate key.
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
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed))
}

struct Seed;
impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Nil]
            .get(index)
            .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [list, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(FromList {
            list: *list,
            result: *result,
            item: None,
            key: None,
            value: None,
            pairs: Vec::new(),
            exhausted: false,
            built: false,
        }))
    }
}

struct FromList {
    list: YieldingRootId,
    result: YieldingRootId,
    item: Option<YieldingRootId>,
    key: Option<YieldingRootId>,
    value: Option<YieldingRootId>,
    pairs: Vec<(YieldingRootId, YieldingRootId)>,
    exhausted: bool,
    built: bool,
}
impl YieldingBifContinuation for FromList {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0;
        while !self.exhausted && reductions < 256 {
            reductions += 1;
            self.pairs
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            if self.item.is_none() {
                match context.pop_list_root(self.list)? {
                    YieldingListCell::Nil => {
                        self.exhausted = true;
                        break;
                    }
                    YieldingListCell::Cons { head } => self.item = Some(head),
                    YieldingListCell::Improper => {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions });
                    }
                }
            }
            let item = self.item.unwrap();
            // OTP erl_map.c::maps_from_list_1_helper validates every pair
            // and the final proper tail before beginning map construction.
            if context.tuple_arity(item)? != Some(2) {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions });
            }
            if self.key.is_none() {
                self.key = Some(context.retain_tuple_element(item, 0)?);
            }
            if self.value.is_none() {
                self.value = Some(context.retain_tuple_element(item, 1)?);
            }
            context.release_root(item)?;
            self.item = None;
            self.pairs
                .push((self.key.take().unwrap(), self.value.take().unwrap()));
        }
        if !self.exhausted {
            return Ok(YieldingBifStep::Yielded { reductions });
        }
        if !self.built {
            // The destination consumes these fresh pair seats only after
            // canonical map publication. Refusal preserves the entire cohort.
            context.replace_root_with_canonical_map(self.result, &self.pairs)?;
            self.pairs.clear();
            self.built = true;
        }
        context.return_root(self.result)?;
        Ok(YieldingBifStep::Complete {
            reductions: reductions.max(1),
        })
    }
}

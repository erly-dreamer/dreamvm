//! Private, publication-free recipes for selected ETS counter updates.
//!
//! The caller qualifies Set/OrderedSet, decodes the complete operation syntax,
//! and retains the exact table row (or unpublished default) before entering
//! this helper. Original tuple fields remain complete-inventory root roles.

use dreamvm_term::{
    PreparedTermBuildPlan, RegionSetTermBuildRejection, SelectedTermBuildProgress,
    SelectedTermBuildSession, SelectedTermBuildStep,
};
use num_bigint::{BigInt, Sign};

pub(super) enum CounterInput {
    Increment(BigInt),
    Single(CounterUpdate),
    Many(Vec<CounterUpdate>),
}

pub(super) struct CounterUpdate {
    /// OTP's one-based small-integer position, qualified by the input decoder.
    pub(super) position: i64,
    pub(super) increment: BigInt,
    pub(super) threshold: Option<(BigInt, BigInt)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CounterFailure {
    Badarg(Option<&'static str>),
    Allocation,
    NotReady,
}

/// Integer state and computed results only, never resident words or table
/// publication authority. No operation mutates a table or publishes a default.
pub(super) struct CounterRecipe {
    fields: Vec<Option<BigInt>>,
    updates: Vec<CounterUpdate>,
    updated_fields: Vec<bool>,
    results: Vec<BigInt>,
    next: usize,
    list_result: bool,
    arithmetic_remaining: Option<usize>,
    no_resize: bool,
    only_immediate_updates: bool,
}

impl CounterRecipe {
    /// Validate every operation against the original row before computing any
    /// update. Repeated positions are subsequently evaluated in supplied order.
    /// On success, transfer the original decoded fields into this recipe. Any
    /// validation or storage refusal leaves that source vector unchanged.
    pub(super) fn prepare(
        input: &CounterInput,
        original: &mut Vec<Option<BigInt>>,
        keypos: usize,
    ) -> Result<Self, CounterFailure> {
        if keypos == 0 || keypos > original.len() {
            return Err(CounterFailure::Badarg(None));
        }
        let count = match input {
            CounterInput::Many(updates) => updates.len(),
            _ => 1,
        };
        let mut updates = Vec::new();
        updates
            .try_reserve_exact(count)
            .map_err(|_| CounterFailure::Allocation)?;
        let mut results = Vec::new();
        results
            .try_reserve_exact(count)
            .map_err(|_| CounterFailure::Allocation)?;
        let mut updated_fields = Vec::new();
        updated_fields
            .try_reserve_exact(original.len())
            .map_err(|_| CounterFailure::Allocation)?;
        updated_fields.resize(original.len(), false);
        let mut push = |update: &CounterUpdate| -> Result<(), CounterFailure> {
            let Ok(position) = usize::try_from(update.position) else {
                return Err(CounterFailure::Badarg(Some("position")));
            };
            if position == keypos {
                return Err(CounterFailure::Badarg(Some("keypos")));
            }
            if position == 0 || position > original.len() {
                return Err(CounterFailure::Badarg(Some("position")));
            }
            if original
                .get(position - 1)
                .and_then(Option::as_ref)
                .is_none()
            {
                return Err(CounterFailure::Badarg(None));
            }
            updated_fields[position - 1] = true;
            updates.push(CounterUpdate {
                position: update.position,
                increment: update.increment.clone(),
                threshold: update.threshold.clone(),
            });
            Ok(())
        };
        match input {
            CounterInput::Increment(increment) => {
                let position = keypos
                    .checked_add(1)
                    .and_then(|value| i64::try_from(value).ok())
                    .ok_or(CounterFailure::Badarg(Some("position")))?;
                push(&CounterUpdate {
                    position,
                    increment: increment.clone(),
                    threshold: None,
                })?;
            }
            CounterInput::Single(update) => push(update)?,
            CounterInput::Many(values) => {
                for update in values {
                    push(update)?;
                }
            }
        }
        Ok(Self {
            fields: std::mem::take(original),
            updates,
            updated_fields,
            results,
            next: 0,
            list_result: matches!(input, CounterInput::Many(_)),
            arithmetic_remaining: None,
            no_resize: true,
            only_immediate_updates: true,
        })
    }

    /// Debit at most `budget` retained limb-work units before the next ordered
    /// operation. Arithmetic uses the selected BIFs' shared BigInt primitives.
    /// No refused result plan can replay an already computed operation.
    pub(super) fn resume(&mut self, budget: usize) -> (bool, usize) {
        if self.next == self.updates.len() {
            return (true, 0);
        }
        let update = &self.updates[self.next];
        let field = usize::try_from(update.position).expect("validated position") - 1;
        let old = self.fields[field]
            .as_ref()
            .expect("validated integer field");
        let limbs = |value: &BigInt| {
            usize::try_from(value.magnitude().bits().div_ceil(64))
                .unwrap_or(usize::MAX)
                .max(1)
        };
        // Charge operand scans, the possible result carry limb, comparison,
        // replacement and result copies before invoking the shared primitive.
        // This is a semantic upper bound, independent of allocator retries.
        let cost = limbs(old)
            .saturating_add(limbs(&update.increment))
            .saturating_add(
                limbs(old)
                    .max(limbs(&update.increment))
                    .saturating_add(1)
                    .saturating_mul(2),
            )
            .saturating_add(
                update
                    .threshold
                    .as_ref()
                    .map_or(0, |(threshold, replacement)| {
                        limbs(threshold).saturating_add(limbs(replacement))
                    }),
            )
            .saturating_add(1);
        let left = self.arithmetic_remaining.get_or_insert(cost);
        let work = (*left).min(budget.max(1));
        *left -= work;
        if *left != 0 {
            return (false, work);
        }
        let mut value = old + &update.increment;
        if let Some((threshold, set_value)) = &update.threshold {
            let wraps = if update.increment.sign() == Sign::Minus {
                &value < threshold
            } else {
                &value > threshold
            };
            if wraps {
                value = set_value.clone();
            }
        }
        let old_storage = otp_integer_update_storage(old);
        let new_storage = otp_integer_update_storage(&value);
        self.no_resize &= old_storage == new_storage;
        self.only_immediate_updates &= old_storage.is_none() && new_storage.is_none();
        self.results.push(value.clone());
        self.fields[field] = Some(value);
        self.next += 1;
        self.arithmetic_remaining = None;
        (self.next == self.updates.len(), work)
    }

    pub(super) fn preserves_update_path(&self, compressed: bool) -> bool {
        self.next == self.updates.len()
            && if compressed {
                self.only_immediate_updates
            } else {
                self.no_resize
            }
    }

    /// Retain a postfix builder for `{ReplacementTuple, Answer}`. Original
    /// fields remain exact complete-inventory ordinals; no table effect occurs.
    pub(super) fn begin_result_plan(
        &self,
        root_count: usize,
        field_count: usize,
        key_override: Option<(usize, usize)>,
    ) -> Result<CounterResultPlan, CounterFailure> {
        if self.next != self.updates.len() {
            return Err(CounterFailure::NotReady);
        }
        if field_count != self.fields.len()
            || field_count > root_count
            || key_override.is_some_and(|(field, role)| field >= field_count || role >= root_count)
        {
            return Err(CounterFailure::Badarg(None));
        }
        Ok(CounterResultPlan {
            session: SelectedTermBuildSession::with_source_root_count(root_count),
            field_count,
            key_override,
            next: 0,
            magnitude: None,
        })
    }
}

// OTP SMALL_BITS is pointer width minus four tag bits (erl_term.h).
// This is the OTP semantic representation, not DREAM's wider immediate range.
pub(super) fn otp_immediate_small(value: i64) -> bool {
    let limit = 1_i64 << (usize::BITS - 5);
    (-limit..limit).contains(&value)
}

fn otp_integer_update_storage(value: &BigInt) -> Option<u64> {
    if i64::try_from(value).ok().is_some_and(otp_immediate_small) {
        None
    } else {
        Some(value.magnitude().bits().div_ceil(u64::from(usize::BITS)) + 1)
    }
}

/// One retained builder, with no resident words. Wide tuple/list assembly and
/// final validation resume through the canonical bounded build session.
pub(super) struct CounterResultPlan {
    session: SelectedTermBuildSession,
    field_count: usize,
    key_override: Option<(usize, usize)>,
    next: usize,
    magnitude: Option<CounterMagnitude>,
}

struct CounterMagnitude {
    limbs: Vec<u64>,
    count: usize,
}

impl CounterResultPlan {
    pub(super) fn resume(
        &mut self,
        recipe: &CounterRecipe,
        budget: usize,
    ) -> Result<(Option<PreparedTermBuildPlan>, usize), CounterFailure> {
        let fields = self.field_count;
        let results = recipe.results.len();
        let result_start = fields.checked_add(1).ok_or(CounterFailure::Allocation)?;
        let result_end = result_start
            .checked_add(results)
            .ok_or(CounterFailure::Allocation)?;
        let answer_end = result_end
            .checked_add(usize::from(recipe.list_result) * 2)
            .ok_or(CounterFailure::Allocation)?;
        let instruction_end = answer_end
            .checked_add(1)
            .ok_or(CounterFailure::Allocation)?;
        let budget = budget.max(1);
        let progress = (|| {
            if self.next == instruction_end {
                return self.session.finish_bounded(budget);
            }
            let progress = if self.next < fields {
                let field = self.next;
                if let Some((key_field, role)) = self.key_override
                    && field == key_field
                {
                    self.session.apply_existing_source_root(role)?;
                    SelectedTermBuildProgress::Complete { work: 1 }
                } else if recipe.updated_fields[field] {
                    let value = recipe.fields[field].as_ref().expect("updated integer");
                    stage_integer(&mut self.session, &mut self.magnitude, value, budget)?
                } else {
                    self.session.apply_existing_source_root(field)?;
                    SelectedTermBuildProgress::Complete { work: 1 }
                }
            } else if self.next == fields {
                self.session
                    .apply_bounded(SelectedTermBuildStep::Tuple(fields), budget)?
            } else if self.next < result_end {
                let value = &recipe.results[self.next - result_start];
                stage_integer(&mut self.session, &mut self.magnitude, value, budget)?
            } else if recipe.list_result && self.next == result_end {
                self.session
                    .apply_bounded(SelectedTermBuildStep::Nil, budget)?
            } else if recipe.list_result && self.next == result_end + 1 {
                self.session
                    .apply_bounded(SelectedTermBuildStep::List(results), budget)?
            } else {
                self.session
                    .apply_bounded(SelectedTermBuildStep::Tuple(2), budget)?
            };
            let work = match progress {
                SelectedTermBuildProgress::Pending { work } => work,
                SelectedTermBuildProgress::Complete { work } => {
                    self.next += 1;
                    work
                }
            };
            Ok((None, work))
        })();
        progress.map_err(|reason| match reason {
            RegionSetTermBuildRejection::Allocation => CounterFailure::Allocation,
            _ => CounterFailure::Badarg(None),
        })
    }
}

/// Materialize one magnitude limb per charged unit. `BigUint::bit` indexes
/// its backing digit directly on both digit layouts, so resuming never walks
/// an already visited prefix. Allocation refusal keeps the same owned limbs.
fn stage_integer(
    session: &mut SelectedTermBuildSession,
    pending: &mut Option<CounterMagnitude>,
    value: &BigInt,
    budget: usize,
) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
    if pending.is_none() {
        let count = usize::try_from(value.magnitude().bits().div_ceil(64))
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let mut limbs = Vec::new();
        limbs
            .try_reserve_exact(count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        *pending = Some(CounterMagnitude { limbs, count });
    }
    let magnitude = pending.as_mut().expect("retained magnitude");
    let start = magnitude.limbs.len();
    let end = magnitude.count.min(start.saturating_add(budget));
    for ordinal in start..end {
        let base = u64::try_from(ordinal)
            .ok()
            .and_then(|ordinal| ordinal.checked_mul(64))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let mut limb = 0;
        for bit in 0..64 {
            if value.magnitude().bit(base + bit) {
                limb |= 1_u64 << bit;
            }
        }
        magnitude.limbs.push(limb);
    }
    let work = end - start;
    if end != magnitude.count || work == budget {
        return Ok(SelectedTermBuildProgress::Pending { work });
    }
    let limbs = std::mem::take(&mut magnitude.limbs);
    match session.apply_owned_integer_magnitude(value.sign() == Sign::Minus, limbs) {
        Ok(()) => {
            *pending = None;
            Ok(SelectedTermBuildProgress::Complete { work: work + 1 })
        }
        Err((limbs, failure)) => {
            magnitude.limbs = limbs;
            Err(failure)
        }
    }
}

/// Bounded tuple replacement and boolean answer for the same point publisher.
/// Source ordinals are original or updated field roots followed by the key.
pub(super) struct ElementResultPlan {
    session: SelectedTermBuildSession,
    fields: usize,
    key_override: Option<usize>,
    next: usize,
}

impl ElementResultPlan {
    pub(super) fn new(fields: usize, key_override: Option<usize>) -> Result<Self, CounterFailure> {
        let roots = fields.checked_add(1).ok_or(CounterFailure::Allocation)?;
        fields.checked_add(3).ok_or(CounterFailure::Allocation)?;
        Ok(Self {
            session: SelectedTermBuildSession::with_source_root_count(roots),
            fields,
            key_override,
            next: 0,
        })
    }

    pub(super) fn resume(
        &mut self,
        budget: usize,
    ) -> Result<(Option<PreparedTermBuildPlan>, usize), CounterFailure> {
        let progress = (|| {
            if self.next == self.fields + 3 {
                return self.session.finish_bounded(budget.max(1));
            }
            let progress = if self.next < self.fields {
                let role = if self.key_override == Some(self.next) {
                    self.fields
                } else {
                    self.next
                };
                self.session.apply_existing_source_root(role)?;
                SelectedTermBuildProgress::Complete { work: 1 }
            } else if self.next == self.fields {
                self.session
                    .apply_bounded(SelectedTermBuildStep::Tuple(self.fields), budget.max(1))?
            } else if self.next == self.fields + 1 {
                self.session.apply_bounded(
                    SelectedTermBuildStep::Atom(&erly_symbols::Atom::known("true")),
                    budget.max(1),
                )?
            } else {
                self.session
                    .apply_bounded(SelectedTermBuildStep::Tuple(2), budget.max(1))?
            };
            let work = match progress {
                SelectedTermBuildProgress::Pending { work } => work,
                SelectedTermBuildProgress::Complete { work } => {
                    self.next += 1;
                    work
                }
            };
            Ok((None, work))
        })();
        progress.map_err(|error| match error {
            RegionSetTermBuildRejection::Allocation => CounterFailure::Allocation,
            _ => CounterFailure::Badarg(None),
        })
    }
}

pub(crate) struct CounterResultPlanOwnerFlight {
    session: crate::resident_owner_transfer::Flight<SelectedTermBuildSession>,
    field_count: usize,
    key_override: Option<(usize, usize)>,
    next: usize,
    magnitude: Option<CounterMagnitude>,
}
impl crate::resident_owner_transfer::Custody for CounterResultPlan {
    type Flight = CounterResultPlanOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<SelectedTermBuildSession>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<SelectedTermBuildSession>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (session_forward, session_inverse) =
            <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare(
                &self.session,
                scope,
                lease,
            )?;
        Ok(((session_forward,), (session_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.session,
            scope,
            lease,
        )?;
        Ok(((),))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.session,
            scope,
            lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (session_storage,) = storage;
        let CounterResultPlan {
            session,
            field_count,
            key_override,
            next,
            magnitude,
        } = self;
        CounterResultPlanOwnerFlight {
            session:
                <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::withdraw(
                    session,
                    session_storage,
                ),
            field_count,
            key_override,
            next,
            magnitude,
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (session_storage,) = storage;
        let CounterResultPlanOwnerFlight {
            session,
            field_count,
            key_override,
            next,
            magnitude,
        } = source;
        CounterResultPlan {
            session: <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::restore(
                session,
                session_storage,
            ),
            field_count,
            key_override,
            next,
            magnitude,
        }
    }
}

pub(crate) struct ElementResultPlanOwnerFlight {
    session: crate::resident_owner_transfer::Flight<SelectedTermBuildSession>,
    fields: usize,
    key_override: Option<usize>,
    next: usize,
}
impl crate::resident_owner_transfer::Custody for ElementResultPlan {
    type Flight = ElementResultPlanOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<SelectedTermBuildSession>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<SelectedTermBuildSession>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (session_forward, session_inverse) =
            <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare(
                &self.session,
                scope,
                lease,
            )?;
        Ok(((session_forward,), (session_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.session,
            scope,
            lease,
        )?;
        Ok(((),))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.session,
            scope,
            lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (session_storage,) = storage;
        let ElementResultPlan {
            session,
            fields,
            key_override,
            next,
        } = self;
        ElementResultPlanOwnerFlight {
            session:
                <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::withdraw(
                    session,
                    session_storage,
                ),
            fields,
            key_override,
            next,
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (session_storage,) = storage;
        let ElementResultPlanOwnerFlight {
            session,
            fields,
            key_override,
            next,
        } = source;
        ElementResultPlan {
            session: <SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::restore(
                session,
                session_storage,
            ),
            fields,
            key_override,
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_prepare_retains_refused_fields_and_transfers_successful_recipe_once() {
        let wide = BigInt::from(1u8) << 130usize;
        let original = vec![
            None,
            Some(BigInt::from(10)),
            Some(wide.clone()),
            Some(BigInt::from(7)),
        ];
        let update = |position, increment| CounterUpdate {
            position,
            increment: BigInt::from(increment),
            threshold: None,
        };
        let invalid = CounterInput::Many(vec![update(2, 2), update(1, 1)]);
        let mut refused = original.clone();
        let refused_storage = refused.as_ptr();
        assert_eq!(
            CounterRecipe::prepare(&invalid, &mut refused, 1)
                .err()
                .expect("key-position update must refuse"),
            CounterFailure::Badarg(Some("keypos"))
        );
        let out_of_bounds = CounterInput::Single(update(5, 1));
        assert_eq!(
            CounterRecipe::prepare(&out_of_bounds, &mut refused, 1)
                .err()
                .expect("out-of-bounds position must refuse"),
            CounterFailure::Badarg(Some("position"))
        );
        let zero_pos = CounterInput::Single(update(0, 1));
        assert_eq!(
            CounterRecipe::prepare(&zero_pos, &mut refused, 1)
                .err()
                .expect("zero position must refuse"),
            CounterFailure::Badarg(Some("position"))
        );
        assert_eq!(
            refused, original,
            "a later invalid operation retains the entire original payload"
        );
        assert_eq!(refused.as_ptr(), refused_storage);

        let input = CounterInput::Many(vec![
            update(2, 2),
            CounterUpdate {
                position: 2,
                increment: BigInt::from(3),
                threshold: Some((BigInt::from(14), BigInt::from(5))),
            },
            update(3, 1),
        ]);
        let mut receipts = Vec::new();
        for budget in [1, 64] {
            let mut fields = original.clone();
            let storage = fields.as_ptr();
            let mut recipe = CounterRecipe::prepare(&input, &mut fields, 1).unwrap();
            assert!(fields.is_empty());
            assert_eq!(
                recipe.fields.as_ptr(),
                storage,
                "success transfers the already admitted backing"
            );
            assert_eq!(recipe.fields, original);
            let mut charged = 0;
            for _ in 0..1024 {
                let (ready, work) = recipe.resume(budget);
                assert!(work <= budget);
                charged += work;
                if ready {
                    break;
                }
            }
            assert_eq!(recipe.next, 3, "all original ordered operations finish");
            assert_eq!(
                recipe.results,
                [BigInt::from(12), BigInt::from(5), &wide + 1]
            );
            assert_eq!(
                recipe.fields,
                [
                    None,
                    Some(BigInt::from(5)),
                    Some(&wide + 1),
                    Some(BigInt::from(7))
                ]
            );
            assert_eq!(recipe.updated_fields, [false, true, true, false]);
            assert_eq!(
                recipe.resume(budget),
                (true, 0),
                "completed arithmetic cannot repeat after result-plan refusal"
            );
            assert!(charged > 0);
            receipts.push(charged);
        }
        assert_eq!(
            receipts[0], receipts[1],
            "slicing preserves the original limb-work receipts"
        );
    }
}

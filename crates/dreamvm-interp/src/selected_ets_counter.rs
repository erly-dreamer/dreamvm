//! Private, publication-free recipes for selected ETS counter updates.
//!
//! The caller qualifies Set/OrderedSet, decodes the complete operation syntax,
//! and retains the exact table row (or unpublished default) before entering
//! this helper. Original tuple fields remain complete-inventory root roles.

use dreamvm_term::{PreparedTermBuildPlan, RegionSetTermBuildRejection};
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
    Badarg,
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
}

impl CounterRecipe {
    /// Validate every operation against the original row before computing any
    /// update. Repeated positions are subsequently evaluated in supplied order.
    pub(super) fn prepare(
        input: &CounterInput,
        original: &[Option<BigInt>],
        keypos: usize,
    ) -> Result<Self, CounterFailure> {
        if keypos == 0 || keypos > original.len() {
            return Err(CounterFailure::Badarg);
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
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(original.len())
            .map_err(|_| CounterFailure::Allocation)?;
        let mut updated_fields = Vec::new();
        updated_fields
            .try_reserve_exact(original.len())
            .map_err(|_| CounterFailure::Allocation)?;
        updated_fields.resize(original.len(), false);
        let mut push = |update: &CounterUpdate| -> Result<(), CounterFailure> {
            let position = usize::try_from(update.position).map_err(|_| CounterFailure::Badarg)?;
            if position == keypos
                || position == 0
                || original.get(position - 1).is_none_or(Option::is_none)
            {
                return Err(CounterFailure::Badarg);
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
                    .ok_or(CounterFailure::Badarg)?;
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
        fields.extend(original.iter().cloned());
        Ok(Self {
            fields,
            updates,
            updated_fields,
            results,
            next: 0,
            list_result: matches!(input, CounterInput::Many(_)),
        })
    }

    /// Advance at most `budget` ordered operations. Full integer arithmetic
    /// uses the same BigInt representation as the selected arithmetic BIFs.
    /// No refused result plan can replay an already computed operation.
    pub(super) fn resume(&mut self, budget: usize) -> (bool, usize) {
        let end = self.updates.len().min(self.next.saturating_add(budget));
        let start = self.next;
        while self.next < end {
            let update = &self.updates[self.next];
            let field = usize::try_from(update.position).expect("validated position") - 1;
            let old = self.fields[field]
                .as_ref()
                .expect("validated integer field");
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
            self.results.push(value.clone());
            self.fields[field] = Some(value);
            self.next += 1;
        }
        (self.next == self.updates.len(), self.next - start)
    }

    /// Build `{ReplacementTuple, Answer}` from the exact original field roles.
    /// `field_roles` are existing complete-inventory ordinals in the supplied
    /// root map. An absent-row caller supplies its qualified key override;
    /// neither that default nor a partial operation list publishes here.
    pub(super) fn result_plan(
        &self,
        root_count: usize,
        field_roles: &[usize],
        key_override: Option<(usize, usize)>,
    ) -> Result<PreparedTermBuildPlan, CounterFailure> {
        if self.next != self.updates.len() {
            return Err(CounterFailure::NotReady);
        }
        if field_roles.len() != self.fields.len()
            || key_override
                .is_some_and(|(field, role)| field >= field_roles.len() || role >= root_count)
        {
            return Err(CounterFailure::Badarg);
        }
        PreparedTermBuildPlan::build(root_count, |builder, roots| {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(field_roles.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for (field, ordinal) in field_roles.iter().copied().enumerate() {
                let value = if let Some((key_field, key_role)) = key_override
                    && key_field == field
                {
                    builder.existing(
                        roots
                            .get(key_role)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?
                } else if self.updated_fields[field] {
                    builder.bigint(
                        self.fields[field]
                            .as_ref()
                            .expect("updated integer")
                            .clone(),
                    )?
                } else {
                    builder.existing(
                        roots
                            .get(ordinal)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?
                };
                fields.push(value);
            }
            let replacement = builder.tuple(&fields)?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(self.results.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for value in &self.results {
                values.push(builder.bigint(value.clone())?);
            }
            let answer = if self.list_result {
                let mut tail = builder.nil()?;
                for value in values.iter().rev().copied() {
                    tail = builder.cons(value, tail)?;
                }
                tail
            } else {
                *values
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
            };
            let result = builder.tuple(&[replacement, answer])?;
            builder.select_result(result)
        })
        .map_err(|reason| match reason {
            RegionSetTermBuildRejection::Allocation => CounterFailure::Allocation,
            _ => CounterFailure::Badarg,
        })
    }
}

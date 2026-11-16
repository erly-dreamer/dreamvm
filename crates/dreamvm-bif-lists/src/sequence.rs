//! Sequence BIFs: `seq/2`, `seq/3`.

use crate::selected_raise;
use dreamvm_bif_traits::{BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, TermNumber};

use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingResumeContext, YieldingResumeFailure,
    YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::RegionSetTermProjectionRejection;

use num_bigint::BigInt as NumBigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};

const SEQ_LOOP_CALLS_PER_SLICE: u32 = 4_000;

#[derive(Clone, Copy)]
enum SelectedSequenceFailure {
    Invalid,
    Allocation,
    Invariant,
}

fn selected_small_arguments<const N: usize>(
    args: BifArgs<'_>,
) -> Result<Option<[i64; N]>, BifArgAccessRejection> {
    let mut values = [0; N];
    for (index, value) in values.iter_mut().enumerate() {
        let Some(small) = args.with_term_ref(index, |value| value.as_small())? else {
            // The original integer admission handles this operand before any
            // later operand is projected, including its exact exception kind.
            return Ok(None);
        };
        *value = small;
    }
    Ok(Some(values))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmallSequenceAdmission {
    Invalid,
    Ready {
        remaining: u64,
        next: i64,
        step: i64,
    },
}

fn small_sequence_2(first: i64, last: i64) -> Option<SmallSequenceAdmission> {
    let (f, l) = (i128::from(first), i128::from(last));
    if f - 1 > l {
        return Some(SmallSequenceAdmission::Invalid);
    }
    let remaining = u64::try_from(l - f + 1).ok()?;
    Some(SmallSequenceAdmission::Ready {
        remaining,
        next: last,
        step: 1,
    })
}

fn small_sequence_3(first: i64, last: i64, step: i64) -> Option<SmallSequenceAdmission> {
    if step == 0 {
        return Some(if first == last {
            SmallSequenceAdmission::Ready {
                remaining: 1,
                next: last,
                step,
            }
        } else {
            SmallSequenceAdmission::Invalid
        });
    }
    let (f, l, i) = (i128::from(first), i128::from(last), i128::from(step));
    if (i > 0 && f - i > l) || (i < 0 && f - i < l) {
        return Some(SmallSequenceAdmission::Invalid);
    }
    let n = ((l - f + i) / i).max(0);
    let remaining = u64::try_from(n).ok()?;
    let next = if remaining == 0 { f } else { i * (n - 1) + f };
    let next = i64::try_from(next).ok()?;
    // For admitted physical small inputs, the actual last lies between the
    // original endpoints. The existing Small builder therefore remains valid.
    Some(SmallSequenceAdmission::Ready {
        remaining,
        next,
        step,
    })
}

fn selected_integer_arg(
    args: BifArgs<'_>,
    index: usize,
) -> Result<NumBigInt, SelectedSequenceFailure> {
    match args.with_term_ref(index, |value| value.as_number()) {
        Ok(Ok(Some(TermNumber::Integer(value)))) => Ok(value),
        Ok(Ok(_)) => Err(SelectedSequenceFailure::Invalid),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(SelectedSequenceFailure::Allocation)
        }
        Ok(Err(_)) | Err(_) => Err(SelectedSequenceFailure::Invariant),
    }
}

/// Evaluates to the BigInt argument at `$index`, or returns from the calling
/// BIF with `$invalid` (a non-integer operand) or the allocation/invariant
/// exception.
macro_rules! integer_argument {
    ($call:expr, $args:expr, $index:expr, $invalid:expr) => {
        match selected_integer_arg($args, $index) {
            Ok(value) => value,
            Err(SelectedSequenceFailure::Invalid) => return selected_raise($call, $invalid),
            Err(SelectedSequenceFailure::Allocation) => {
                return selected_raise($call, ExceptionSpec::SystemLimit);
            }
            Err(SelectedSequenceFailure::Invariant) => {
                return selected_raise($call, ExceptionSpec::RustPanic);
            }
        }
    };
}

// ---------------------------------------------------------------------------
// lists:seq/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// Selected lexical `lists:seq/2` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "seq",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_seq_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_small_arguments::<2>(args) {
        Ok(Some([first, last])) => match small_sequence_2(first, last) {
            Some(SmallSequenceAdmission::Ready {
                remaining,
                next,
                step,
            }) => {
                return dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_sequence(
                    remaining, next, step,
                ));
            }
            Some(SmallSequenceAdmission::Invalid) => {
                return selected_raise(call, ExceptionSpec::FunctionClause);
            }
            None => {}
        },
        Ok(None) => {}
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_raise(call, ExceptionSpec::RustPanic),
    }
    let f = integer_argument!(call, args, 0, ExceptionSpec::FunctionClause);
    let l = integer_argument!(call, args, 1, ExceptionSpec::FunctionClause);
    if &f - 1u32 > l {
        return selected_raise(call, ExceptionSpec::FunctionClause);
    }
    let count = if f > l {
        0
    } else {
        let count = &l - &f + 1u32;
        let Some(count) = count.to_u64() else {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        };
        count
    };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_sequence_of_selected(
        count,
        l,
        NumBigInt::one(),
        f,
    ))
}

// ---------------------------------------------------------------------------
// lists:seq/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// Selected lexical `lists:seq/3` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "seq",
    arity = 3,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_seq_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_small_arguments::<3>(args) {
        Ok(Some([first, last, step])) => match small_sequence_3(first, last, step) {
            Some(SmallSequenceAdmission::Ready {
                remaining,
                next,
                step,
            }) => {
                return dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_sequence(
                    remaining, next, step,
                ));
            }
            Some(SmallSequenceAdmission::Invalid) => {
                return selected_raise(call, ExceptionSpec::Badarg);
            }
            None => {}
        },
        Ok(None) => {}
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_raise(call, ExceptionSpec::RustPanic),
    }
    let f = integer_argument!(call, args, 0, ExceptionSpec::Badarg);
    let l = integer_argument!(call, args, 1, ExceptionSpec::Badarg);
    let i = integer_argument!(call, args, 2, ExceptionSpec::Badarg);
    if i.is_zero() {
        if f != l {
            return selected_raise(call, ExceptionSpec::Badarg);
        }
        return dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_sequence_of_selected(
            1,
            l,
            NumBigInt::zero(),
            f,
        ));
    }
    let bound = &f - &i;
    let valid = if i.is_positive() {
        bound <= l
    } else {
        bound >= l
    };
    if !valid {
        return selected_raise(call, ExceptionSpec::Badarg);
    }
    let n = (&l - &f + &i) / &i;
    let n = if n.is_negative() {
        NumBigInt::zero()
    } else {
        n
    };
    let Some(n) = n.to_u64() else {
        return selected_raise(call, ExceptionSpec::SystemLimit);
    };
    let final_value = if n == 0 { f.clone() } else { &i * (n - 1) + &f };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_sequence_of_selected(
        n,
        final_value,
        i,
        f,
    ))
}

fn start_sequence_of_selected(
    remaining: u64,
    last: NumBigInt,
    increment: NumBigInt,
    first: NumBigInt,
) -> YieldingBifStart {
    match (last.to_i64(), increment.to_i64(), first.to_i64()) {
        (Some(next), Some(step), Some(first))
            if (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX)
                .contains(&first)
                && (dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX)
                    .contains(&next) =>
        {
            start_sequence(remaining, next, step)
        }
        _ => start_big_sequence(remaining, last, increment),
    }
}

fn start_sequence(remaining: u64, next: i64, increment: i64) -> YieldingBifStart {
    YieldingBifStart::new(SequenceSeed {
        remaining,
        next: SequenceNext::Small { next, increment },
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SequenceNext {
    Small {
        next: i64,
        increment: i64,
    },
    Big {
        next: NumBigInt,
        increment: NumBigInt,
    },
}

struct SequenceSeed {
    remaining: u64,
    next: SequenceNext,
}

impl YieldingBifSeed for SequenceSeed {
    fn root_seed_count(&self) -> usize {
        1
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Nil)
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(SequenceContinuation {
            remaining: self.remaining,
            next: self.next,
            result: *result,
        }))
    }
}

struct SequenceContinuation {
    remaining: u64,
    next: SequenceNext,
    result: YieldingRootId,
}

struct PreparedSequenceGroup {
    plan: dreamvm_term::PreparedTermBuildPlan,
    next: SequenceNext,
    remaining: u64,
}

fn prepare_sequence_group(
    remaining: u64,
    next: &SequenceNext,
    elements: u64,
) -> Result<PreparedSequenceGroup, YieldingResumeFailure> {
    let mut remaining = remaining;
    let mut next = next.clone();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
        let mut tail = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        for _ in 0..elements {
            let head = match &next {
                SequenceNext::Small { next, .. } => builder.small(*next)?,
                SequenceNext::Big { next, .. } => builder.bigint(next.clone())?,
            };
            tail = builder.cons(head, tail)?;
            remaining -= 1;
            if remaining > 0 {
                match &mut next {
                    SequenceNext::Small { next, increment } => {
                        *next = next
                            .checked_sub(*increment)
                            .expect("validated sequence remains inside i64");
                    }
                    SequenceNext::Big { next, increment } => *next -= &*increment,
                }
            }
        }
        builder.select_result(tail)
    })
    .map_err(|_| YieldingResumeFailure::Build)?;
    Ok(PreparedSequenceGroup {
        plan,
        next,
        remaining,
    })
}

fn sequence_batch_fits(batch_groups: u64) -> bool {
    dreamvm_term::snapshot_young_capacity(0)
        .is_some_and(|capacity| capacity.request_fits((batch_groups * 8) as usize))
}

impl YieldingBifContinuation for SequenceContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0;
        while reductions < SEQ_LOOP_CALLS_PER_SLICE {
            if self.remaining == 0 {
                context.return_root(self.result)?;
                return Ok(YieldingBifStep::Complete { reductions });
            }
            // The first ordinary group refreshes this checked-build interval's
            // occupancy. Later probes borrow those current scalar facts only;
            // a failed speculative request would leave sticky, oversized GC debt.
            if reductions != 0
                && matches!(self.next, SequenceNext::Small { .. })
                && self.remaining >= 4
            {
                let batch_groups = u64::from(SEQ_LOOP_CALLS_PER_SLICE - reductions)
                    .min(self.remaining / 4)
                    .min(256);
                if batch_groups > 1 && sequence_batch_fits(batch_groups) {
                    let batch =
                        prepare_sequence_group(self.remaining, &self.next, batch_groups * 4)?;
                    if context.try_replace_root_with_plan(
                        self.result,
                        &[self.result],
                        batch.plan,
                    )? {
                        self.next = batch.next;
                        self.remaining = batch.remaining;
                        reductions += batch_groups as u32;
                        continue;
                    }
                    // A refused batch still admits original groups until the
                    // exact four-element heap boundary needs collection.
                }
            }
            let elements = match self.remaining {
                1 => 1,
                2 | 3 => 2,
                _ => 4,
            };
            // Keep OTP lists.erl's whole loop group before the original heap
            // check. Boxed heads contribute their actual normalized words.
            // Neither authoritative cursor nor debit advances on refusal.
            let group = prepare_sequence_group(self.remaining, &self.next, elements)?;
            if !context.try_replace_root_with_plan(self.result, &[self.result], group.plan)? {
                return Ok(YieldingBifStep::Yielded { reductions });
            }
            self.next = group.next;
            self.remaining = group.remaining;
            reductions += 1;
            if elements == 1 {
                context.return_root(self.result)?;
                return Ok(YieldingBifStep::Complete { reductions });
            }
        }
        Ok(YieldingBifStep::Yielded { reductions })
    }
}

fn start_big_sequence(remaining: u64, next: NumBigInt, increment: NumBigInt) -> YieldingBifStart {
    YieldingBifStart::new(SequenceSeed {
        remaining,
        next: SequenceNext::Big { next, increment },
    })
}

#[cfg(test)]
mod group_tests {
    use super::*;

    #[test]
    fn speculative_batch_probe_keeps_original_group_capacity_debt() {
        // Leave room for two original groups, but not a four-group batch.
        dreamvm_term::set_young_alloc_cap(dreamvm_term::STACK_HEAP_RESERVED_WORDS + 16, 0);
        for _ in 0..2 {
            assert!(!sequence_batch_fits(4));
            assert!(!dreamvm_term::young_alloc_pressure());
            assert_eq!(dreamvm_term::take_young_capacity_request(), None);
            assert!(dreamvm_term::request_young_capacity(8));
            dreamvm_term::commit_young_alloc_words(8);
        }
        assert!(!sequence_batch_fits(4));
        assert!(!dreamvm_term::request_young_capacity(8));
        assert_eq!(
            dreamvm_term::take_young_capacity_request()
                .unwrap()
                .additional_words(),
            8,
        );
        dreamvm_term::clear_young_alloc_cap();
    }

    #[test]
    fn batched_small_groups_match_sequential_group_stock_and_progress() {
        let original = SequenceNext::Small {
            next: 20,
            increment: 1,
        };
        let batch = prepare_sequence_group(20, &original, 16).unwrap();
        let mut remaining = 20;
        let mut next = original;
        let mut words = 0;
        for _ in 0..4 {
            let group = prepare_sequence_group(remaining, &next, 4).unwrap();
            words += group.plan.complete_heap_words().unwrap();
            remaining = group.remaining;
            next = group.next;
        }
        assert_eq!(batch.plan.complete_heap_words(), Some(words));
        assert_eq!(batch.remaining, remaining);
        assert_eq!(batch.next, next);
    }

    #[test]
    fn staged_three_element_sequence_keeps_two_then_one_without_advancing_source() {
        let original = SequenceNext::Small {
            next: 3,
            increment: 1,
        };
        let group = prepare_sequence_group(3, &original, 2).unwrap();
        assert_eq!(
            original,
            SequenceNext::Small {
                next: 3,
                increment: 1
            }
        );
        assert_eq!(group.plan.complete_heap_words(), Some(4));
        assert_eq!(group.remaining, 1);
        assert_eq!(
            group.next,
            SequenceNext::Small {
                next: 1,
                increment: 1
            }
        );
        // Retiring a refused candidate leaves the same original group available.
        drop(group);
        let group = prepare_sequence_group(3, &original, 2).unwrap();
        let last = prepare_sequence_group(group.remaining, &group.next, 1).unwrap();
        assert_eq!(last.plan.complete_heap_words(), Some(2));
        assert_eq!(last.remaining, 0);
        assert_eq!(
            last.next,
            SequenceNext::Small {
                next: 1,
                increment: 1
            }
        );
    }

    #[test]
    fn staged_big_group_uses_normalized_head_words_at_both_small_boundaries() {
        let boundary = NumBigInt::from(1_u64) << 59_usize;
        for (next, increment, expected_words) in [
            (&boundary + 1, NumBigInt::from(1), 8),
            (boundary.clone(), NumBigInt::from(1), 6),
            (-&boundary, NumBigInt::from(1), 6),
            (-&boundary - 1, NumBigInt::from(-1), 6),
            (NumBigInt::from(1_u64) << 80_usize, NumBigInt::from(1), 10),
        ] {
            let original = SequenceNext::Big {
                next: next.clone(),
                increment: increment.clone(),
            };
            let group = prepare_sequence_group(3, &original, 2).unwrap();
            assert_eq!(group.plan.complete_heap_words(), Some(expected_words));
            assert_eq!(group.remaining, 1);
            assert_eq!(
                group.next,
                SequenceNext::Big {
                    next: &next - &increment - &increment,
                    increment: increment.clone(),
                }
            );
            assert_eq!(original, SequenceNext::Big { next, increment });
        }
    }
}

#[cfg(test)]
mod small_admission_tests {
    use super::*;
    use dreamvm_term::fixnum::{FIXNUM_MAX, FIXNUM_MIN};

    #[test]
    fn sequence_admission_preserves_empty_direction_zero_and_physical_boundaries() {
        use SmallSequenceAdmission::{Invalid, Ready};
        for (first, last, expected) in [
            (
                1,
                0,
                Ready {
                    remaining: 0,
                    next: 0,
                    step: 1,
                },
            ),
            (
                1,
                1,
                Ready {
                    remaining: 1,
                    next: 1,
                    step: 1,
                },
            ),
            (5, 3, Invalid),
            (
                FIXNUM_MIN,
                FIXNUM_MIN,
                Ready {
                    remaining: 1,
                    next: FIXNUM_MIN,
                    step: 1,
                },
            ),
            (
                FIXNUM_MAX,
                FIXNUM_MAX,
                Ready {
                    remaining: 1,
                    next: FIXNUM_MAX,
                    step: 1,
                },
            ),
            (
                FIXNUM_MIN,
                FIXNUM_MAX,
                Ready {
                    remaining: 1_u64 << 60,
                    next: FIXNUM_MAX,
                    step: 1,
                },
            ),
        ] {
            assert_eq!(small_sequence_2(first, last), Some(expected));
        }
        for (first, last, step, expected) in [
            (
                1,
                0,
                1,
                Ready {
                    remaining: 0,
                    next: 1,
                    step: 1,
                },
            ),
            (
                0,
                1,
                -1,
                Ready {
                    remaining: 0,
                    next: 0,
                    step: -1,
                },
            ),
            (
                5,
                1,
                -2,
                Ready {
                    remaining: 3,
                    next: 1,
                    step: -2,
                },
            ),
            (
                1,
                10,
                3,
                Ready {
                    remaining: 4,
                    next: 10,
                    step: 3,
                },
            ),
            (2, 0, 1, Invalid),
            (0, 2, -1, Invalid),
            (1, 2, 0, Invalid),
            (
                FIXNUM_MIN,
                FIXNUM_MIN,
                0,
                Ready {
                    remaining: 1,
                    next: FIXNUM_MIN,
                    step: 0,
                },
            ),
            (
                FIXNUM_MAX,
                FIXNUM_MAX,
                0,
                Ready {
                    remaining: 1,
                    next: FIXNUM_MAX,
                    step: 0,
                },
            ),
            (
                FIXNUM_MAX,
                FIXNUM_MIN,
                -1,
                Ready {
                    remaining: 1_u64 << 60,
                    next: FIXNUM_MIN,
                    step: -1,
                },
            ),
        ] {
            assert_eq!(small_sequence_3(first, last, step), Some(expected));
        }
    }

    #[test]
    fn widened_count_refuses_u64_overflow_instead_of_wrapping() {
        assert_eq!(small_sequence_2(i64::MIN, i64::MAX), None);
        assert_eq!(small_sequence_3(i64::MIN, i64::MAX, 1), None);
        assert_eq!(small_sequence_3(i64::MAX, i64::MIN, -1), None);
    }
}

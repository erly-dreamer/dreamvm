//! Sequence BIFs: `seq/2`, `seq/3`.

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

#[cfg(feature = "small-seq-admission")]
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

#[cfg(feature = "small-seq-admission")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmallSequenceAdmission {
    Invalid,
    Ready {
        remaining: u64,
        next: i64,
        step: i64,
    },
}

#[cfg(feature = "small-seq-admission")]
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

#[cfg(feature = "small-seq-admission")]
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

fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("selected sequence admission has not installed another terminal")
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
    #[cfg(feature = "small-seq-admission")]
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
    let f = match selected_integer_arg(args, 0) {
        Ok(value) => value,
        Err(SelectedSequenceFailure::Invalid) => {
            return selected_raise(call, ExceptionSpec::FunctionClause);
        }
        Err(SelectedSequenceFailure::Allocation) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(SelectedSequenceFailure::Invariant) => {
            return selected_raise(call, ExceptionSpec::RustPanic);
        }
    };
    let l = match selected_integer_arg(args, 1) {
        Ok(value) => value,
        Err(SelectedSequenceFailure::Invalid) => {
            return selected_raise(call, ExceptionSpec::FunctionClause);
        }
        Err(SelectedSequenceFailure::Allocation) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(SelectedSequenceFailure::Invariant) => {
            return selected_raise(call, ExceptionSpec::RustPanic);
        }
    };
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
    #[cfg(feature = "small-seq-admission")]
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
    macro_rules! integer_argument {
        ($index:expr) => {
            match selected_integer_arg(args, $index) {
                Ok(value) => value,
                Err(SelectedSequenceFailure::Invalid) => {
                    return selected_raise(call, ExceptionSpec::Badarg);
                }
                Err(SelectedSequenceFailure::Allocation) => {
                    return selected_raise(call, ExceptionSpec::SystemLimit);
                }
                Err(SelectedSequenceFailure::Invariant) => {
                    return selected_raise(call, ExceptionSpec::RustPanic);
                }
            }
        };
    }
    let f = integer_argument!(0);
    let l = integer_argument!(1);
    let i = integer_argument!(2);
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
            let elements = match self.remaining {
                1 => 1,
                2 | 3 => 2,
                _ => 4,
            };
            for _ in 0..elements {
                match &self.next {
                    SequenceNext::Small { next, .. } => {
                        let next = *next;
                        context.replace_root(self.result, &[self.result], |builder, roots| {
                            let head = builder.small(next)?;
                            let tail = builder.existing(roots.get(0).ok_or(
                                dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                            )?)?;
                            let list = builder.cons(head, tail)?;
                            builder.select_result(list)
                        })?;
                    }
                    SequenceNext::Big { next, .. } => {
                        let next = next.clone();
                        context.replace_root(self.result, &[self.result], |builder, roots| {
                            let head = builder.bigint(next)?;
                            let tail = builder.existing(roots.get(0).ok_or(
                                dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                            )?)?;
                            let list = builder.cons(head, tail)?;
                            builder.select_result(list)
                        })?;
                    }
                }
                self.remaining -= 1;
                if self.remaining > 0 {
                    match &mut self.next {
                        SequenceNext::Small { next, increment } => {
                            *next = next
                                .checked_sub(*increment)
                                .expect("validated sequence remains inside i64");
                        }
                        SequenceNext::Big { next, increment } => {
                            *next -= &*increment;
                        }
                    }
                }
            }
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

#[cfg(all(test, feature = "small-seq-admission"))]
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
                    remaining: 1_u64 << 61,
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
                    remaining: 1_u64 << 61,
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

//! Sequence BIFs: `seq/2`, `seq/3`.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, TermNumber};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::extra_reductions::charge_extra_reductions;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingResumeContext, YieldingResumeFailure,
    YieldingRootId, YieldingRootSeed,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermProjectionRejection;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use num_bigint::BigInt as NumBigInt;
use num_traits::{One, Signed, ToPrimitive, Zero};

const SEQ_LOOP_CALLS_PER_SLICE: u32 = 4_000;

/// Extract an arbitrary-precision integer from a `seq/2,3` argument.
///
/// OTP's head guards are `is_integer(First), is_integer(Last)` (and `Inc`),
/// which are true for bignums, and the body arithmetic is arbitrary precision
/// throughout. `lists:seq(1 bsl 70, (1 bsl 70) + 2)` is therefore a perfectly
/// ordinary three-element sequence of bignums, not an error -- probed on the
/// pinned OTP 29.0.5. What bounds a sequence is the element *count*, not the
/// magnitude of its endpoints.
///
/// The small/big boundary is likewise non-observable, so an `i64` outside
/// DREAM's immediate small-int range arrives as [`ReprView::BigInt`] and must
/// be accepted the same way.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn seq_int_arg(t: &Term) -> Option<NumBigInt> {
    match t.view() {
        ReprView::Int(v) => Some(NumBigInt::from(v)),
        ReprView::BigInt(b) => Some(b.clone()),
        _ => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedSequenceFailure {
    Invalid,
    Allocation,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `lists:seq/2`: return integer sequence `[First, ..., Last]` with step 1.
///
/// OTP's only clause guards `is_integer(First), is_integer(Last),
/// First-1 =< Last`, with no `error(badarg, ...)` fall-through. A non-integer
/// argument or a `First-1 > Last` range fails the guard and raises
/// `function_clause`, not `badarg` (verified against OTP 29.0.5).
/// `lists:seq(1, 0)` returns `[]` (the `First-1 =< Last` guard holds).
///
/// Contrast `seq/3`, which OTP terminates with an explicit
/// `seq(First, Last, Inc) -> error(badarg, ...)` clause, so its shape failures
/// stay `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "seq",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_seq_2(first: Term, last: Term) -> Result<NativeOutcome, Exception> {
    let Some(f) = seq_int_arg(&first) else {
        return Err(Exception::function_clause_no_interner());
    };
    let Some(l) = seq_int_arg(&last) else {
        return Err(Exception::function_clause_no_interner());
    };
    // OTP guard `First-1 =< Last`. The only "backward" input that is not an
    // error is `First = Last + 1` (e.g. `seq(1, 0) -> []`); anything more
    // backward fails the guard -> function_clause.
    if &f - 1u32 > l {
        return Err(Exception::function_clause_no_interner());
    }
    if f > l {
        // e.g. seq(1, 0) -> []  (First-1 =< Last holds, seq_loop(0,...) -> [])
        return Ok(NativeOutcome::Return(Term::nil()));
    }
    // OTP computes the count with bignums, so it never overflows. What it
    // cannot survive is *building* a list of more than `u64::MAX` cells --
    // that is the `system_limit` boundary, and it is a bound on the count,
    // never on the endpoints.
    let count = &l - &f + 1u32;
    let Some(count) = count.to_u64() else {
        return Err(Exception::system_limit_no_interner());
    };
    Ok(start_sequence_of(count, l, NumBigInt::one(), f))
}

/// Selected lexical `lists:seq/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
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

/// `lists:seq/3`: return integer sequence `[First, First+Inc, ..., Last]`.
///
/// Special case: `seq(Same, Same, 0)` returns `[Same]`. `Inc = 0` with
/// `First != Last` raises `badarg`. `Inc > 0` requires `First - Inc =< Last`;
/// `Inc < 0` requires `First - Inc >= Last`.
///
/// # Errors
///
/// Raises `badarg` on a non-integer argument, an invalid range for the sign of
/// `Inc`, or `Inc = 0` with `First != Last`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "seq",
    arity = 3,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_seq_3(first: Term, last: Term, inc: Term) -> Result<NativeOutcome, Exception> {
    let Some(f) = seq_int_arg(&first) else {
        return Err(Exception::badarg_no_interner());
    };
    let Some(l) = seq_int_arg(&last) else {
        return Err(Exception::badarg_no_interner());
    };
    let Some(i) = seq_int_arg(&inc) else {
        return Err(Exception::badarg_no_interner());
    };
    // OTP: seq(Same, Same, 0) -> [Same].
    if i.is_zero() {
        if f == l {
            return Ok(NativeOutcome::Return(Term::cons(
                Term::bigint(f),
                Term::nil(),
            )));
        } else {
            return Err(Exception::badarg_no_interner());
        }
    }
    // OTP: (Inc > 0 andalso First - Inc =< Last) orelse (Inc < 0 andalso First - Inc >= Last)
    let bound = &f - &i;
    let valid = if i.is_positive() {
        bound <= l
    } else {
        bound >= l
    };
    if !valid {
        return Err(Exception::badarg_no_interner());
    }
    // Compute N = (Last - First + Inc) div Inc.
    // OTP: `lib/stdlib/src/lists.erl` `N = (Last - First + Inc) div Inc`.
    // Erlang's `div` and num-bigint's `/` both truncate toward zero.
    let n = (&l - &f + &i) / &i;
    let n = if n.is_negative() {
        NumBigInt::zero()
    } else {
        n
    };
    // OTP's arithmetic never overflows; what it cannot survive is building a
    // list of more than `u64::MAX` cells. That is the `system_limit`
    // boundary, and it bounds the count, never the endpoints.
    let Some(n) = n.to_u64() else {
        return Err(Exception::system_limit_no_interner());
    };
    if n == 0 {
        return Ok(NativeOutcome::Return(Term::nil()));
    }
    let final_value = &i * (n - 1) + &f;
    Ok(start_sequence_of(n, final_value, i, f))
}

/// Selected lexical `lists:seq/3` admission.
#[cfg(feature = "term-heap-kernel-migration")]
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

/// Start a sequence walk, choosing the `i64` fast path when the whole walk
/// stays inside `i64`.
///
/// The continuation descends from `last` to `first` by `increment`, so every
/// intermediate value lies between the two endpoints: if both fit `i64`, the
/// entire walk does. Only a sequence that genuinely leaves the `i64` range
/// pays for arbitrary-precision state.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_sequence_of(
    remaining: u64,
    last: NumBigInt,
    increment: NumBigInt,
    first: NumBigInt,
) -> NativeOutcome {
    match (last.to_i64(), increment.to_i64(), first.to_i64()) {
        (Some(next), Some(step), Some(_)) => start_sequence(remaining, next, step),
        _ => start_big_sequence(remaining, last, increment),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_sequence_of_selected(
    remaining: u64,
    last: NumBigInt,
    increment: NumBigInt,
    first: NumBigInt,
) -> YieldingBifStart {
    match (last.to_i64(), increment.to_i64(), first.to_i64()) {
        (Some(next), Some(step), Some(_)) => start_sequence(remaining, next, step),
        _ => start_big_sequence(remaining, last, increment),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_sequence(remaining: u64, next: i64, increment: i64) -> NativeOutcome {
    let mut continuation = Box::new(SequenceContinuation {
        remaining,
        next,
        increment,
        result: Term::nil(),
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct SequenceContinuation {
    remaining: u64,
    next: i64,
    increment: i64,
    result: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for SequenceContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut reductions = 0;
        while reductions < SEQ_LOOP_CALLS_PER_SLICE {
            reductions += 1;
            let elements = match self.remaining {
                0 => {
                    return YieldingBifStep::Complete {
                        result: Ok(std::mem::replace(&mut self.result, Term::nil())),
                        reductions,
                    };
                }
                1 => 1,
                2 | 3 => 2,
                _ => 4,
            };

            for _ in 0..elements {
                let tail = std::mem::replace(&mut self.result, Term::nil());
                self.result = Term::cons(Term::from(self.next), tail);
                self.remaining -= 1;
                if self.remaining > 0 {
                    self.next = self
                        .next
                        .checked_sub(self.increment)
                        .expect("validated sequence remains inside i64");
                }
            }
            if elements == 1 {
                return YieldingBifStep::Complete {
                    result: Ok(std::mem::replace(&mut self.result, Term::nil())),
                    reductions,
                };
            }
        }

        YieldingBifStep::Yielded { reductions }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new(std::iter::once(&mut self.result))
    }

    fn term_root_count(&self) -> usize {
        1
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_sequence(remaining: u64, next: i64, increment: i64) -> YieldingBifStart {
    YieldingBifStart::new(SequenceSeed {
        remaining,
        next: SequenceNext::Small { next, increment },
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
struct SequenceSeed {
    remaining: u64,
    next: SequenceNext,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
struct SequenceContinuation {
    remaining: u64,
    next: SequenceNext,
    result: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_big_sequence(remaining: u64, next: NumBigInt, increment: NumBigInt) -> NativeOutcome {
    let mut continuation = Box::new(BigSequenceContinuation {
        remaining,
        next,
        increment,
        result: Term::nil(),
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

/// The arbitrary-precision counterpart of [`SequenceContinuation`], used when a
/// sequence's endpoints leave the `i64` range.
///
/// Same descend-and-prepend walk; the batching of the `i64` loop is dropped
/// because a bignum step allocates anyway, so the per-element bookkeeping is
/// not what costs.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct BigSequenceContinuation {
    remaining: u64,
    next: NumBigInt,
    increment: NumBigInt,
    result: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for BigSequenceContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut reductions = 0;
        while self.remaining > 0 {
            if reductions >= SEQ_LOOP_CALLS_PER_SLICE {
                return YieldingBifStep::Yielded { reductions };
            }
            let tail = std::mem::replace(&mut self.result, Term::nil());
            // `Term::bigint` demotes an in-range value to an immediate, so a
            // sequence straddling the small/big boundary produces exactly the
            // representations OTP does on each side of it.
            self.result = Term::cons(Term::bigint(self.next.clone()), tail);
            self.remaining -= 1;
            if self.remaining > 0 {
                self.next -= &self.increment;
            }
            reductions += 1;
        }
        YieldingBifStep::Complete {
            result: Ok(std::mem::replace(&mut self.result, Term::nil())),
            reductions,
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new(std::iter::once(&mut self.result))
    }

    fn term_root_count(&self) -> usize {
        1
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_big_sequence(remaining: u64, next: NumBigInt, increment: NumBigInt) -> YieldingBifStart {
    YieldingBifStart::new(SequenceSeed {
        remaining,
        next: SequenceNext::Big { next, increment },
    })
}

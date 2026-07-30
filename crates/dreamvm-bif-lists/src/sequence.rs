//! Sequence BIFs: `seq/2`, `seq/3`.

use dreamvm_error::{
    Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep,
    extra_reductions::charge_extra_reductions,
};
use dreamvm_term::{ReprView, Term};

const SEQ_LOOP_CALLS_PER_SLICE: u32 = 4_000;

/// Extract an i64 from a `seq/2,3` integer argument, accepting both the
/// immediate small-int and the boxed-bignum representations.
///
/// An `i64` outside the immediate small-int range is stored as a boxed
/// `BigInt` and viewed as [`ReprView::BigInt`], not [`ReprView::Int`]; the
/// small/big boundary is non-observable, so `seq`'s `First`/`Last`/`Inc` must
/// accept a large-but-valid endpoint. OTP 29.0.1:
/// `lists:seq(1 bsl 61, (1 bsl 61) + 3)` returns the four-element bignum list,
/// not `badarg`. A bignum genuinely outside i64 range yields `None` (the caller
/// raises `badarg`): such a sequence's count would exceed `i64`, which DREAM
/// treats as the `system_limit`-equivalent correctness bound.
fn seq_int_arg(t: &Term) -> Option<i64> {
    match t.view() {
        ReprView::Int(v) => Some(v),
        ReprView::BigInt(b) => num_traits::ToPrimitive::to_i64(b),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// lists:seq/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:seq/2`: return integer sequence `[First, ..., Last]` with step 1.
///
/// OTP's only clause guards `is_integer(First), is_integer(Last),
/// First-1 =< Last`, with no `error(badarg, ...)` fall-through. A non-integer
/// argument or a `First-1 > Last` range fails the guard and raises
/// `function_clause`, not `badarg` (verified against OTP 29.0.1).
/// `lists:seq(1, 0)` returns `[]` (the `First-1 =< Last` guard holds).
///
/// Contrast `seq/3`, which OTP terminates with an explicit
/// `seq(First, Last, Inc) -> error(badarg, ...)` clause, so its shape failures
/// stay `badarg`.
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
    if f.saturating_sub(1) > l {
        return Err(Exception::function_clause_no_interner());
    }
    if f > l {
        // e.g. seq(1, 0) -> []  (First-1 =< Last holds, seq_loop(0,...) -> [])
        return Ok(NativeOutcome::Return(Term::nil()));
    }
    // OTP computes the count with bignums, so it never overflows; an i64
    // overflow here means the sequence is larger than DREAM can represent.
    // OTP would hit a `system_limit` building such a list; DREAM raises
    // `badarg` as the correctness bound (never a silently-wrapped value).
    let count = match l.checked_sub(f).and_then(|d| d.checked_add(1)) {
        Some(c) => c,
        None => return Err(Exception::badarg_no_interner()),
    };
    Ok(start_sequence(count as u64, l, 1))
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
    if i == 0 {
        if f == l {
            return Ok(NativeOutcome::Return(Term::cons(
                Term::from(f),
                Term::nil(),
            )));
        } else {
            return Err(Exception::badarg_no_interner());
        }
    }
    // OTP: (Inc > 0 andalso First - Inc =< Last) orelse (Inc < 0 andalso First - Inc >= Last)
    let valid = if i > 0 {
        f.saturating_sub(i) <= l
    } else {
        f.saturating_sub(i) >= l
    };
    if !valid {
        return Err(Exception::badarg_no_interner());
    }
    // Compute N = (Last - First + Inc) div Inc.
    // OTP: `lib/stdlib/src/lists.erl:540` `N = (Last - First + Inc) div Inc`.
    // OTP uses bignums and never overflows; an i64 overflow here means the
    // sequence exceeds what DREAM can represent. OTP would hit `system_limit`
    // building such a list; DREAM raises `badarg` as the correctness bound
    // (never a silently-wrapped value).
    let n = match l
        .checked_sub(f)
        .and_then(|d| d.checked_add(i))
        .map(|num| (num / i).max(0))
    {
        Some(n) => n,
        None => return Err(Exception::badarg_no_interner()),
    };
    if n == 0 {
        return Ok(NativeOutcome::Return(Term::nil()));
    }
    let final_value = i
        .checked_mul(n - 1)
        .and_then(|offset| f.checked_add(offset))
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(start_sequence(n as u64, final_value, i))
}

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

struct SequenceContinuation {
    remaining: u64,
    next: i64,
    increment: i64,
    result: Term,
}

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

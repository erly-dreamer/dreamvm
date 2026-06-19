//! Sequence BIFs: `seq/2`, `seq/3`.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::construction::vec_to_list;

/// Extract an i64 from a `seq/2,3` integer argument, accepting both the
/// immediate small-int and the boxed-bignum representations.
///
/// After the narrow-Term flip (ADR 0013) an `i64` outside the `i61` immediate
/// range is stored as a boxed `BigInt` and viewed as [`ReprView::BigInt`], not
/// [`ReprView::Int`]; the small/big boundary is non-observable, so `seq`'s
/// `First`/`Last`/`Inc` must accept a large-but-valid endpoint. OTP 29.0.1:
/// `lists:seq(1 bsl 61, (1 bsl 61) + 3)` returns the four-element bignum list,
/// not `badarg`. A bignum genuinely outside i64 range yields `None` (the caller
/// raises `badarg`): such a sequence's count would exceed `i64`, which DREAM
/// already treats as the `system_limit`-equivalent correctness bound.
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

/// `lists:seq/2` -- return integer sequence `[First, ..., Last]` with step 1.
///
/// OTP: `lib/stdlib/src/lists.erl:478` `seq(First, Last) when is_integer(First),
/// is_integer(Last), First-1 =< Last` is the ONLY clause -- unlike `seq/3` it
/// has no `error(badarg, ...)` fall-through. A non-integer argument or a
/// `First-1 > Last` range fails the guard and raises `function_clause`, NOT
/// `badarg`. Verified against OTP 29.0.1: `lists:seq(5, 3)`, `lists:seq(2, 0)`,
/// and `lists:seq(a, 5)` all raise `error:function_clause`, while
/// `lists:seq(1, 0)` returns `[]` (`First-1 =< Last`, i.e. `0 =< 0`, holds, so
/// `seq_loop(0, ...) -> []`).
///
/// (Contrast `seq/3`, which OTP terminates with an explicit
/// `seq(First, Last, Inc) -> error(badarg, ...)` clause, so its shape failures
/// stay `badarg`.)
#[dreamvm_bif_macro::bif(module = "lists", name = "seq", arity = 2, cost = 3)]
pub fn bif_seq_2(first: Term, last: Term) -> Result<Term, Exception> {
    let Some(f) = seq_int_arg(&first) else {
        return Err(Exception::function_clause_no_interner());
    };
    let Some(l) = seq_int_arg(&last) else {
        return Err(Exception::function_clause_no_interner());
    };
    // OTP guard `First-1 =< Last`. The only "backward" input that is NOT an
    // error is `First = Last + 1` (e.g. `seq(1, 0) -> []`); anything more
    // backward fails the guard -> function_clause.
    if f.saturating_sub(1) > l {
        return Err(Exception::function_clause_no_interner());
    }
    if f > l {
        // e.g. seq(1, 0) -> []  (First-1 =< Last holds, seq_loop(0,...) -> [])
        return Ok(Term::nil());
    }
    // OTP computes the count with bignums, so it never overflows; an i64
    // overflow here means the sequence is larger than DREAM can represent.
    // OTP would hit a `system_limit` building such a list; DREAM raises
    // `badarg` as the correctness bound (never a silently-wrapped value).
    let count = match l.checked_sub(f).and_then(|d| d.checked_add(1)) {
        Some(c) => c,
        None => return Err(Exception::badarg_no_interner()),
    };
    let mut elems: Vec<Term> = Vec::with_capacity(count as usize);
    let mut v = f;
    for _ in 0..count {
        elems.push(Term::from(v));
        v = match v.checked_add(1) {
            Some(next) => next,
            None => break,
        };
    }
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:seq/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:seq/3` -- return integer sequence `[First, First+Inc, ..., Last]`.
///
/// OTP: `lib/stdlib/src/lists.erl:532` `seq(First, Last, Inc) when
/// is_integer(First), is_integer(Last), is_integer(Inc), ...`.
/// Special case: `seq(Same, Same, 0)` returns `[Same]`. Inc = 0 and First !=
/// Last raises `badarg`. Inc > 0 requires `First - Inc =< Last`; Inc < 0
/// requires `First - Inc >= Last`.
///
/// OTP line 532-552.
#[dreamvm_bif_macro::bif(module = "lists", name = "seq", arity = 3, cost = 3)]
pub fn bif_seq_3(first: Term, last: Term, inc: Term) -> Result<Term, Exception> {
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
            return Ok(Term::cons(Term::from(f), Term::nil()));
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
    let mut elems: Vec<Term> = Vec::with_capacity(n as usize);
    let mut v = f;
    for k in 0..n {
        elems.push(Term::from(v));
        // The last element does not need a successor; only advance if more
        // remain, and treat overflow of `First + k*Inc` as `badarg`.
        if k + 1 < n {
            v = match v.checked_add(i) {
                Some(next) => next,
                None => return Err(Exception::badarg_no_interner()),
            };
        }
    }
    Ok(vec_to_list(elems))
}

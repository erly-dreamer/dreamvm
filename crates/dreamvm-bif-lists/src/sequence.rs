//! Sequence BIFs: `seq/2`, `seq/3`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::construction::vec_to_list;

// ---------------------------------------------------------------------------
// lists:seq/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:seq/2` -- return integer sequence `[First, ..., Last]` with step 1.
///
/// OTP: `lib/stdlib/src/lists.erl:478` `seq(First, Last) when is_integer(First),
/// is_integer(Last), First-1 =< Last`.
/// `seq(1, 0)` returns `[]`. Raises `badarg` on non-integer arguments or
/// if `First - 1 > Last` (i.e. the sequence would be empty backwards).
///
/// Exact OTP rule: `First - 1 =< Last` must hold; if `First > Last + 1`,
/// raises `badarg`. `seq(1, 0, 1)` -> `[]` (handled via seq/3 delegation).
/// seq/2 is equivalent to seq/3 with Inc = 1.
#[dreamvm_bif_macro::bif(module = "lists", name = "seq", arity = 2, cost = 3)]
pub fn bif_seq_2(first: Term, last: Term) -> Result<Term, Exception> {
    let f = match first.0 {
        Repr::Int(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let l = match last.0 {
        Repr::Int(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP: First - 1 =< Last must hold.
    // OTP: `lib/stdlib/src/lists.erl:478` -- guard is `First-1 =< Last`.
    if f.saturating_sub(1) > l {
        return Err(Exception::badarg_no_interner());
    }
    if f > l {
        // e.g. seq(1, 0) -> []
        return Ok(Term(Repr::Nil));
    }
    let count = (l - f + 1) as usize;
    let elems: Vec<Term> = (0..count as i64).map(|i| Term::from(f + i)).collect();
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
    let f = match first.0 {
        Repr::Int(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let l = match last.0 {
        Repr::Int(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let i = match inc.0 {
        Repr::Int(v) => v,
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP: seq(Same, Same, 0) -> [Same].
    if i == 0 {
        if f == l {
            return Ok(Term(Repr::Cons(Box::new((Term::from(f), Term(Repr::Nil))))));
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
    let n = ((l - f + i) / i).max(0) as usize;
    let elems: Vec<Term> = (0..n as i64).map(|k| Term::from(f + k * i)).collect();
    Ok(vec_to_list(elems))
}

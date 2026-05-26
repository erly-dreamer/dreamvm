//! Sort and merge BIFs: `sort/1`, `sort/2` (higher-order, deferred),
//! `keysort/2`, `usort/1`, `merge/2`, `merge/3`, `umerge/2`, `umerge/3`.
//!
//! Note: `sort/2` (with comparator fun), `usort/2`, `merge3/3`, `umerge3/3`
//! require a higher-order Fun argument and are deferred. See module-level
//! doc in `lib.rs` for the engineering reason.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::construction::{term_to_vec, vec_to_list};

// ---------------------------------------------------------------------------
// lists:sort/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:sort/1` -- return a sorted copy of `List`.
///
/// OTP: `lib/stdlib/src/lists.erl:1073` `sort([X, Y | L] = L0) when X =< Y -> ...`.
/// Sort is stable (equal elements maintain relative order). Uses BEAM term
/// ordering. Raises `badarg` on non-list input.
///
/// Implementation: collect into Vec, sort with `sort_by` using BEAM `Ord`,
/// re-build as list. Rust's `sort_by` is stable.
#[dreamvm_bif_macro::bif(module = "lists", name = "sort", arity = 1, cost = 5)]
pub fn bif_sort_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    elems.sort();
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:keysort/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keysort/2` -- sort a list of tuples by the Nth element.
///
/// OTP: `lib/stdlib/src/lists.erl:1508` `keysort(Index, TupleList)`.
/// N is 1-indexed. The sort is stable (equal keys maintain relative order).
/// Raises `badarg` if N < 1, N is not an integer, any element is not a
/// tuple with at least N elements, or the input is not a list.
#[dreamvm_bif_macro::bif(module = "lists", name = "keysort", arity = 2, cost = 5)]
pub fn bif_keysort_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.0 {
        Repr::Int(v) if v >= 1 => v as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    // Validate all elements are tuples with at least n_int elements.
    for e in &elems {
        match &e.0 {
            Repr::Tuple(v) if v.len() >= n_int => {}
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    // Stable sort by key at position n_int - 1.
    elems.sort_by(|a, b| {
        let ka = match &a.0 {
            Repr::Tuple(v) => &v[n_int - 1],
            _ => unreachable!("validated above"),
        };
        let kb = match &b.0 {
            Repr::Tuple(v) => &v[n_int - 1],
            _ => unreachable!("validated above"),
        };
        ka.cmp(kb)
    });
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:usort/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:usort/1` -- sort and remove duplicates from `List`.
///
/// OTP: `lib/stdlib/src/lists.erl` `usort/1`. Like `sort/1` but removes
/// elements that compare equal (retains the first occurrence).
/// Raises `badarg` on non-list input.
#[dreamvm_bif_macro::bif(module = "lists", name = "usort", arity = 1, cost = 5)]
pub fn bif_usort_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    elems.sort();
    elems.dedup();
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:merge/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:merge/2` -- merge two sorted lists into a sorted list.
///
/// OTP: `lib/stdlib/src/lists.erl` `merge(List1, List2)`. Both lists must
/// be sorted. When two elements compare equal, the element from `List1` comes
/// first (stability). Raises `badarg` on non-list input.
#[dreamvm_bif_macro::bif(module = "lists", name = "merge", arity = 2, cost = 5)]
pub fn bif_merge_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    let a = term_to_vec(&list1).ok_or_else(Exception::badarg_no_interner)?;
    let b = term_to_vec(&list2).ok_or_else(Exception::badarg_no_interner)?;
    Ok(vec_to_list(merge_vecs(a, b)))
}

// ---------------------------------------------------------------------------
// lists:merge/3 -- OTP stdlib (merge/1 is deferred -- needs fun)
// ---------------------------------------------------------------------------

/// `lists:merge/3` -- merge two sorted lists with a comparator.
///
/// OTP: `lib/stdlib/src/lists.erl` `merge(Fun, List1, List2)` (OTP 26+).
/// Deferred: requires calling a `Fun` term into the interpreter (higher-order).
/// The 3-arg `merge/3` with a fun-first arg is the higher-order form; at v0.3
/// DREAM ships the 2-arg merge only. The Fun-based form requires the
/// `Dispatcher::apply_fun` surface (layer 7 call from a layer-6 BIF).
///
/// Temporary placeholder registered as `lists:merge/3` at v0.3 -- raises
/// `badarg` to signal "not yet" rather than silently producing wrong results.
/// This slot will be replaced when the fun-invocation surface ships.
#[dreamvm_bif_macro::bif(module = "lists", name = "merge", arity = 3, cost = 5)]
pub fn bif_merge_3(
    _fun_or_list1: Term,
    _list1_or_list2: Term,
    _list2: Term,
) -> Result<Term, Exception> {
    // Higher-order fun-based merge: deferred to the fun-invocation surface.
    // Engineering reason: merge/3's Fun argument must be called back into the
    // interpreter (layer 7); this is not possible from a layer-6 BIF without
    // a circular dependency. This will be resolved alongside the
    // dreamvm-interp opcode-coverage gap.
    Err(Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// lists:umerge/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:umerge/2` -- merge two sorted lists and remove duplicates.
///
/// OTP: `lib/stdlib/src/lists.erl` `umerge(List1, List2)`. Both lists must
/// be sorted and already free of duplicates (or the result may contain
/// duplicates from crossing-boundary equal elements). Elements equal under
/// `==` retain the one from `List1`. Raises `badarg` on non-list input.
#[dreamvm_bif_macro::bif(module = "lists", name = "umerge", arity = 2, cost = 5)]
pub fn bif_umerge_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    let a = term_to_vec(&list1).ok_or_else(Exception::badarg_no_interner)?;
    let b = term_to_vec(&list2).ok_or_else(Exception::badarg_no_interner)?;
    let merged = merge_vecs(a, b);
    // Dedup preserving first (List1 priority via merge semantics).
    let mut result: Vec<Term> = Vec::new();
    for elem in merged {
        if result.last() != Some(&elem) {
            result.push(elem);
        }
    }
    Ok(vec_to_list(result))
}

// ---------------------------------------------------------------------------
// lists:umerge/3 -- OTP stdlib (higher-order, deferred)
// ---------------------------------------------------------------------------

/// `lists:umerge/3` -- higher-order umerge (deferred).
///
/// Requires calling a `Fun` argument; deferred for same reason as `merge/3`.
#[dreamvm_bif_macro::bif(module = "lists", name = "umerge", arity = 3, cost = 5)]
pub fn bif_umerge_3(_fun: Term, _list1: Term, _list2: Term) -> Result<Term, Exception> {
    Err(Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// Internal merge helper
// ---------------------------------------------------------------------------

/// Stable merge of two sorted `Vec<Term>` using BEAM term ordering.
///
/// When elements are equal, prefers the element from `a` (List1), which
/// matches OTP's merge stability contract.
fn merge_vecs(a: Vec<Term>, b: Vec<Term>) -> Vec<Term> {
    let mut result = Vec::with_capacity(a.len() + b.len());
    let mut ai = a.into_iter().peekable();
    let mut bi = b.into_iter().peekable();
    loop {
        let take_a = match (ai.peek(), bi.peek()) {
            (Some(x), Some(y)) => x <= y,
            (Some(_), None) => {
                result.extend(ai);
                break;
            }
            (None, Some(_)) => {
                result.extend(bi);
                break;
            }
            (None, None) => break,
        };
        if take_a {
            result.push(ai.next().unwrap());
        } else {
            result.push(bi.next().unwrap());
        }
    }
    result
}

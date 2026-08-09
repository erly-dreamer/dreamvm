//! Sort and merge BIFs: `sort/1`, `keysort/2`, `usort/1`, `merge/2`, `umerge/2`.
//!
//! Comparator-fun variants (`sort/2`, `usort/2`, `merge/3`, `umerge/3`) live in
//! the crate's higher-order registry and resumable callback path.
//!
//! Deduplication in `usort/1` and `umerge/2` uses BEAM `==` (numeric coercion),
//! not `=:=`. Both `usort_1(X, [Y | L]) when X == Y` and
//! `umerge2_1(..., H2) when H2 == HdM` use that operator.
//!
//! OTP's sort and merge functions are stable. When an integer and float are
//! equal under `==`, the input representative must retain its position.
//! `cmp_equiv` supplies that comparison to Rust's stable sort rather than the
//! total-order tie-break in `Term::cmp`.

use std::cmp::Ordering;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::construction::{term_to_vec, vec_to_list};

/// BEAM `=<` ordering, which is what OTP's sort and merge predicates use.
///
/// This is [`Term::cmp_arith`] (OTP `erts_cmp(_,_,0,0)`), NOT [`Term::cmp`].
/// The two differ on cross-type numbers in both directions: the arithmetic
/// order interleaves integers and floats by value and reports `==`-equal ones
/// as `Equal` (so a stable sort keeps their input order, matching OTP), while
/// the exact order sorts every integer before every float and never inspects
/// the values. Using the exact order here would order `lists:sort([2, 1.5])`
/// as `[2, 1.5]` where OTP answers `[1.5, 2]`.
fn cmp_equiv(a: &Term, b: &Term) -> Ordering {
    a.cmp_arith(b)
}

// ---------------------------------------------------------------------------
// lists:sort/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:sort/1`: return a sorted copy of `List`.
///
/// Stable (equal elements maintain relative order) under BEAM term ordering.
/// `sort/1` is pure-Erlang with head clauses (`[X,Y|L]`, `[_]`, `[]`) and no
/// `badarg` fall-through: an improper or non-list input pattern-fails the inner
/// split recursion and raises `function_clause`, not `badarg` (verified against
/// OTP 29.0.5).
#[dreamvm_bif_macro::bif(module = "lists", name = "sort", arity = 1, cost = 5)]
pub fn bif_sort_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::function_clause_no_interner)?;
    elems.sort_by(cmp_equiv);
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:keysort/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keysort/2`: sort a list of tuples by the Nth element.
///
/// `N` is 1-indexed. The sort is stable (equal keys maintain relative order).
///
/// # Errors
///
/// Error classes mirror the pure-Erlang shape (verified against OTP 29.0.5):
///
/// - `N` not a positive integer fails the head guard `is_integer(I), I > 0`,
///   so no clause matches and the call raises `function_clause`.
/// - Valid `N` but `L` is improper or not a list: the inner
///   `case L of [] | [_] | [X,Y|T]` matches no clause and raises
///   `{case_clause, L}`.
/// - Valid `N`, a proper list of two or more elements, but an element is not a
///   tuple with at least `N` elements: `element/2` inside the `[X,Y|T]` clause
///   raises `badarg`.
/// - An empty or single-element list returns `L` unchanged with no element
///   validation. So `keysort(2, [{1}])`, `keysort(5, [{1,a}])`, and even
///   `keysort(1, [notuple])` all return the one-element list as-is; the
///   out-of-range key (or non-tuple element) is never touched.
/// - A *positive bignum* `N` passes the head guard (`is_integer/1` is true for
///   bignums), so it follows the same two paths: a 0/1-element list comes back
///   verbatim, and a list of two or more raises `badarg` from `element/2`.
///   Every DREAM small integer is i61-bounded, so a `BigInt` position is
///   necessarily wider than BEAM's 2^24-1 tuple arity ceiling; `usize::MAX`
///   models that exactly. Probed on the pinned OTP 29.0.5 with `N = 1 bsl 70`:
///   `lists:keysort(N, [{a,1}])` is `[{a,1}]` and
///   `lists:keysort(N, [{a,1},{b,2}])` is `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "keysort", arity = 2, cost = 5)]
pub fn bif_keysort_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.view() {
        ReprView::Int(v) if v >= 1 => v as usize,
        ReprView::BigInt(v) if v.sign() == num_bigint::Sign::Plus => usize::MAX,
        // OTP head guard `is_integer(I), I > 0` -> function_clause on miss.
        _ => return Err(Exception::function_clause_no_interner()),
    };
    // OTP's `case L of [] | [_] | [X,Y|T]` requires a proper list; an improper
    // or non-list `L` raises `{case_clause, L}` (the unmatched value).
    let mut elems =
        term_to_vec(&list).ok_or_else(|| Exception::case_clause_no_interner(list.clone()))?;
    // OTP short-circuits `[] -> L` and `[_] -> L` BEFORE any `element/2` call,
    // so a 0/1-element list is returned verbatim -- no tuple-shape validation.
    // Only the `[X,Y|T]` clause (2+ elements) applies `element(I, _)`, which is
    // where a non-tuple element or an out-of-range key raises `badarg`.
    if elems.len() < 2 {
        return Ok(vec_to_list(elems));
    }
    // Validate all elements are tuples with at least n_int elements.
    for e in &elems {
        match e.view() {
            ReprView::Tuple(v) if v.len() >= n_int => {}
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    // Stable sort by key at position n_int - 1.
    elems.sort_by(|a, b| {
        let ka = match a.view() {
            ReprView::Tuple(v) => &v[n_int - 1],
            _ => unreachable!("validated above"),
        };
        let kb = match b.view() {
            ReprView::Tuple(v) => &v[n_int - 1],
            _ => unreachable!("validated above"),
        };
        // BEAM `==` ordering on keys: keysort is stable and keeps input order
        // on `==`-equal keys (`keysort(1, [{1.0,a},{1,b}]) ->
        // [{1.0,a},{1,b}]`). Using `Term::cmp` here would apply the
        // `Int < Float` tie-break and reorder equal-keyed tuples.
        cmp_equiv(ka, kb)
    });
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:usort/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:usort/1`: sort and remove duplicates from `List`.
///
/// Like `sort/1` but removes elements that compare equal, retaining the first
/// occurrence. Pure-Erlang head clauses with no `badarg` fall-through: an
/// improper or non-list input raises `function_clause`, not `badarg` (verified
/// against OTP 29.0.5).
#[dreamvm_bif_macro::bif(module = "lists", name = "usort", arity = 1, cost = 5)]
pub fn bif_usort_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::function_clause_no_interner)?;
    // Stable sort under BEAM `==` ordering so the first occurrence of an
    // `==`-equivalence class survives in input order (`usort([1.0,1]) ->
    // [1.0]`). A plain `Ord` sort would reorder `1`/`1.0` and keep the wrong
    // representative.
    elems.sort_by(cmp_equiv);
    // Dedup under BEAM `==` (numeric coercion), retaining the first occurrence.
    // OTP `lists.erl:2116` guards `usort_1(X, [Y | L]) when X == Y`.
    elems.dedup_by(|a, b| b.cmp_equiv_eq(a));
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:merge/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:merge/2`: merge two sorted lists into a sorted list.
///
/// Both lists must be sorted. When two elements compare equal, the element
/// from `List1` comes first (stability).
///
/// # Errors
///
/// Pure-Erlang head clauses with no `badarg` fall-through: an improper or
/// non-list argument raises `function_clause` (verified against OTP 29.0.5).
#[dreamvm_bif_macro::bif(module = "lists", name = "merge", arity = 2, cost = 5)]
pub fn bif_merge_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    let a = term_to_vec(&list1).ok_or_else(Exception::function_clause_no_interner)?;
    let b = term_to_vec(&list2).ok_or_else(Exception::function_clause_no_interner)?;
    Ok(vec_to_list(merge_vecs(a, b)))
}

// ---------------------------------------------------------------------------
// lists:umerge/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:umerge/2`: merge two sorted lists and remove duplicates.
///
/// Both lists must be sorted and already free of duplicates (otherwise the
/// result may contain duplicates from crossing-boundary equal elements).
/// Elements equal under `==` retain the one from `List1`.
///
/// # Errors
///
/// Pure-Erlang head clauses with no `badarg` fall-through: an improper or
/// non-list argument raises `function_clause` (verified against OTP 29.0.5).
#[dreamvm_bif_macro::bif(module = "lists", name = "umerge", arity = 2, cost = 5)]
pub fn bif_umerge_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    let a = term_to_vec(&list1).ok_or_else(Exception::function_clause_no_interner)?;
    let b = term_to_vec(&list2).ok_or_else(Exception::function_clause_no_interner)?;
    let merged = merge_vecs(a, b);
    // Dedup under BEAM `==` (numeric coercion), preserving the first
    // occurrence. OTP `lists.erl:3457` guards `umerge2_1(..., H2) when
    // H2 == HdM`. Equal-under-`==` adjacent elements collapse to one.
    let mut result: Vec<Term> = Vec::new();
    for elem in merged {
        if result.last().is_none_or(|last| !last.cmp_equiv_eq(&elem)) {
            result.push(elem);
        }
    }
    Ok(vec_to_list(result))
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
            // On `==`-equal elements, take from `a` (List1) first -- OTP's
            // merge stability. `cmp_equiv` returns Equal on numeric ties so
            // the List1 representative survives (`merge([1.0],[1]) ->
            // [1.0,1]`).
            (Some(x), Some(y)) => cmp_equiv(x, y) != Ordering::Greater,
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

//! Sort and merge BIFs: `sort/1`, `keysort/2`, `usort/1`, `merge/2`, `umerge/2`.
//!
//! Note: `sort/2` (with comparator fun), `usort/2`, `merge/3`, `umerge/3`
//! require a higher-order Fun argument and are NOT registered. See module-level
//! doc in `lib.rs` for the engineering reason. The interp returns `undef` for
//! those MFAs, which is BEAM-faithful for unimplemented functions.
//!
// Deduplication in usort/1 and umerge/2 uses BEAM `==` (numeric coercion),
// NOT `=:=`. OTP source: `lib/stdlib/src/lists.erl:2116`
// `usort_1(X, [Y | L]) when X == Y -> usort_1(X, L);` and
// `lib/stdlib/src/lists.erl:3457` `umerge2_1(..., H2) when H2 == HdM -> ...`
// both guard with the `==` operator. So `usort([1, 1.0])` dedups to one
// element. We model `==` via `Term::cmp_equiv_eq`, not Rust `PartialEq`
// (which is `=:=`).
//
// Representative ordering for `==`-equal-but-`=:=`-distinct elements (e.g.
// `1` vs `1.0`): OTP's sort/merge are stable and keep INPUT order on such
// ties (`lists:sort([1.0,1]) -> [1.0,1]`, `lists:usort([1.0,1]) -> [1.0]`).
// `Term`'s `Ord` forces `Int < Float` as a sound total-order tie-break, so
// sorting directly under `Ord` would reorder numerically-equal elements and
// pick the wrong surviving representative. We therefore sort/merge under the
// BEAM `==` ordering (`cmp_equiv`, which returns Equal on numeric equality)
// with a STABLE sort, preserving input order on ties exactly as OTP does.
// OTP source: `lib/stdlib/src/lists.erl` sort/merge are stable; numeric
// `==` is `erts/emulator/beam/erl_arith.c::erts_cmp` with CMP_EQ.

use std::cmp::Ordering;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::construction::{term_to_vec, vec_to_list};

/// BEAM `==` ordering: like `Term::cmp` but treats `==`-equal (numeric-
/// coercion) terms as `Equal` rather than applying the `Int < Float`
/// tie-break. Used with a STABLE sort/merge so that numerically-equal
/// elements keep their input order, matching OTP's stable sort/merge.
fn cmp_equiv(a: &Term, b: &Term) -> Ordering {
    if a.cmp_equiv_eq(b) {
        Ordering::Equal
    } else {
        a.cmp(b)
    }
}

// ---------------------------------------------------------------------------
// lists:sort/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:sort/1` -- return a sorted copy of `List`.
///
/// OTP: `lib/stdlib/src/lists.erl:1084` `sort([X, Y | L] = L0) when X =< Y -> ...`.
/// Sort is stable (equal elements maintain relative order). Uses BEAM term
/// ordering. `sort/1` is pure-Erlang with head clauses (`[X,Y|L]`, `[_]`, `[]`)
/// and no `badarg` fall-through: an improper or non-list input pattern-fails
/// the inner split recursion and raises `function_clause`, NOT `badarg`.
/// Verified against OTP 29.0.1: `lists:sort([3,1|2])` and `lists:sort(foo)`
/// both raise `error:function_clause`.
///
/// Implementation: collect into Vec, stable-sort under BEAM `==` ordering
/// (so numerically-equal `Int`/`Float` keep input order), re-build as list.
#[dreamvm_bif_macro::bif(module = "lists", name = "sort", arity = 1, cost = 5)]
pub fn bif_sort_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::function_clause_no_interner)?;
    elems.sort_by(cmp_equiv);
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:keysort/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keysort/2` -- sort a list of tuples by the Nth element.
///
/// OTP: `lib/stdlib/src/lists.erl:1517`
/// `keysort(I, L) when is_integer(I), I > 0 -> case L of ... end`.
/// N is 1-indexed. The sort is stable (equal keys maintain relative order).
///
/// Error classes (verified against OTP 29.0.1, mirroring the pure-Erlang shape):
/// - `N` not a positive integer -> the head guard `is_integer(I), I > 0` fails,
///   so no clause matches -> `function_clause`
///   (`lists:keysort(0, L)`, `lists:keysort(a, L)`).
/// - Valid `N` but `L` is improper / not a list -> the inner
///   `case L of [] | [_] | [X,Y|T]` matches no clause -> `{case_clause, L}`
///   (`lists:keysort(1, foo)` -> `{case_clause, foo}`).
/// - Valid `N`, proper list of 2+ elements, but an element is not a tuple with
///   at least `N` elements -> `element/2` inside the `[X,Y|T]` clause raises
///   `badarg` (`lists:keysort(1, [{1,a}, notuple])` -> `badarg`).
/// - Empty or single-element list -> OTP's `[] -> L` / `[_] -> L` clauses return
///   `L` *unchanged with NO element validation*. So `keysort(2, [{1}])`,
///   `keysort(5, [{1,a}])`, and even `keysort(1, [notuple])` all return the
///   one-element list as-is rather than raising `badarg` -- the out-of-range
///   key (or non-tuple element) is never touched. Verified against OTP 29.0.1.
#[dreamvm_bif_macro::bif(module = "lists", name = "keysort", arity = 2, cost = 5)]
pub fn bif_keysort_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.view() {
        ReprView::Int(v) if v >= 1 => v as usize,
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

/// `lists:usort/1` -- sort and remove duplicates from `List`.
///
/// OTP: `lib/stdlib/src/lists.erl:2075` `usort/1`. Like `sort/1` but removes
/// elements that compare equal (retains the first occurrence). Pure-Erlang
/// head clauses, no `badarg` fall-through: an improper or non-list input
/// raises `function_clause`, NOT `badarg`. Verified against OTP 29.0.1:
/// `lists:usort([3,1|2])` and `lists:usort(foo)` both raise
/// `error:function_clause`.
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

/// `lists:merge/2` -- merge two sorted lists into a sorted list.
///
/// OTP: `lib/stdlib/src/lists.erl:1238` `merge(List1, List2)`. Both lists must
/// be sorted. When two elements compare equal, the element from `List1` comes
/// first (stability). Pure-Erlang head clauses (`[_|_]`/`[]` combinations), no
/// `badarg` fall-through: an improper or non-list argument raises
/// `function_clause`. Verified against OTP 29.0.1:
/// `lists:merge([1|2], [3])` raises `error:function_clause`.
#[dreamvm_bif_macro::bif(module = "lists", name = "merge", arity = 2, cost = 5)]
pub fn bif_merge_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    let a = term_to_vec(&list1).ok_or_else(Exception::function_clause_no_interner)?;
    let b = term_to_vec(&list2).ok_or_else(Exception::function_clause_no_interner)?;
    Ok(vec_to_list(merge_vecs(a, b)))
}

// lists:merge/3 is NOT registered: higher-order fun comparator cannot be
// called from a layer-6 BIF without a circular dependency (requires
// Dispatcher::apply_fun at layer 7). The interp returns `undef` on attempted
// call, which is the BEAM-faithful response for unimplemented functions.
// Deferred to v0.4 alongside the fun-invocation / opcode-coverage work.

// ---------------------------------------------------------------------------
// lists:umerge/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:umerge/2` -- merge two sorted lists and remove duplicates.
///
/// OTP: `lib/stdlib/src/lists.erl:2243` `umerge(List1, List2)`. Both lists must
/// be sorted and already free of duplicates (or the result may contain
/// duplicates from crossing-boundary equal elements). Elements equal under
/// `==` retain the one from `List1`. Pure-Erlang head clauses, no `badarg`
/// fall-through: an improper or non-list argument raises `function_clause`.
/// Verified against OTP 29.0.1: `lists:umerge([1|2], [3])` raises
/// `error:function_clause`.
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

// lists:umerge/3 is NOT registered: same engineering reason as merge/3
// (higher-order fun comparator requires Dispatcher::apply_fun). Deferred
// to v0.4. The interp returns `undef` on attempted call.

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

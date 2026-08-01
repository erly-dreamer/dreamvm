//! Key-tuple operations: `keydelete/3`, `keyreplace/4`, `keystore/4`,
//! `keytake/3`.
//!
//! All key comparisons use BEAM `==` (numeric coercion): OTP's
//! `key_element_matches` tests each tuple element with `CMP_EQ(key, element)`,
//! where `CMP_EQ` is BEAM `==`.
//!
//! ## Error class: function_clause, not badarg, on guard failure
//!
//! `keydelete/3`, `keyreplace/4`, `keystore/4`, and `keytake/3` are
//! pure-Erlang functions in OTP. Each has a head guard like
//! `when is_integer(N), N > 0` (and `keyreplace`/`keystore` additionally check
//! `is_tuple(New)`). When the guard fails, no clause matches, so OTP raises
//! `function_clause`, not `badarg`. The native BIFs mirror that: an invalid
//! `N` raises `function_clause`, and a non-tuple `New` raises
//! `function_clause`.
//!
//! Contrast `keyfind/3`, `keysearch/3`, and `keymember/3`: those are C BIFs
//! that raise `badarg` on an invalid `N`. The pure-Erlang versus C distinction
//! determines the error class.

use dreamvm_error::Exception;
use dreamvm_term::{ReprOwned, ReprView, Term};

use crate::construction::{false_term, value_atom_term, vec_to_list};

// ---------------------------------------------------------------------------
// lists:keydelete/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keydelete/3`: remove the first tuple whose Nth element equals `Key`.
///
/// Returns the list with the first matching tuple removed, or the list
/// unchanged if no tuple matches.
///
/// # Errors
///
/// An invalid `N` (not a positive integer) or a non-list `List` raises
/// `function_clause` (the pure-Erlang head guard and inner recursion match no
/// clause), not `badarg` (verified against OTP 29.0.1).
#[dreamvm_bif_macro::bif(module = "lists", name = "keydelete", arity = 3, cost = 3)]
pub fn bif_keydelete_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    // Pass 1: borrow-only scan to find the match position (allocates nothing).
    let Some(mp) = scan_first_key_match(&key, n_int, &list)? else {
        // Miss: return the original list verbatim. OTP rebuilds cell-for-cell
        // here; the value is identical so this is observationally the same.
        return Ok(list);
    };
    // Pass 2: rebuild prefix ++ suffix_after_match (the matched cell is dropped).
    // The input list is owned by the BIF, so `into_repr_owned` consumes the
    // cells we walk past; the suffix at the match becomes the tail as-is.
    let (prefix, suffix) = split_at_owned(list, mp)?;
    let mut rest = suffix;
    for p in prefix.into_iter().rev() {
        rest = Term::cons(p, rest);
    }
    Ok(rest)
}

// ---------------------------------------------------------------------------
// lists:keyreplace/4 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keyreplace/4`: replace the first tuple whose Nth element equals
/// `Key` with `NewTuple`.
///
/// If no match, returns the list unchanged.
///
/// # Errors
///
/// When the head guard fails (`N` not a positive integer, or `NewTuple` not a
/// tuple), no clause matches and OTP raises `function_clause`, not `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "keyreplace", arity = 4, cost = 3)]
pub fn bif_keyreplace_4(
    key: Term,
    n: Term,
    list: Term,
    new_tuple: Term,
) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    if !matches!(new_tuple.view(), ReprView::Tuple(_)) {
        // OTP head guard `is_tuple(New)` fails -> function_clause.
        return Err(Exception::function_clause_no_interner());
    }
    let Some(mp) = scan_first_key_match(&key, n_int, &list)? else {
        return Ok(list);
    };
    let (prefix, suffix) = split_at_owned(list, mp)?;
    // Replace: prefix ++ [new_tuple] ++ suffix.
    let mut rest = Term::cons(new_tuple, suffix);
    for p in prefix.into_iter().rev() {
        rest = Term::cons(p, rest);
    }
    Ok(rest)
}

// ---------------------------------------------------------------------------
// lists:keystore/4 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keystore/4`: replace or append a tuple whose Nth element equals
/// `Key`.
///
/// If a match is found, replaces the first match with `NewTuple`. If not,
/// appends `NewTuple`.
///
/// # Errors
///
/// Guard failure (`N` not a positive integer, or `NewTuple` not a tuple)
/// raises `function_clause`, not `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "keystore", arity = 4, cost = 3)]
pub fn bif_keystore_4(key: Term, n: Term, list: Term, new_tuple: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    if !matches!(new_tuple.view(), ReprView::Tuple(_)) {
        // OTP head guard `is_tuple(New)` fails -> function_clause.
        return Err(Exception::function_clause_no_interner());
    }
    let mut cur = list;
    let mut prefix: Vec<Term> = Vec::new();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => {
                // Miss: append new_tuple. `prefix` holds every element.
                prefix.push(new_tuple);
                return Ok(vec_to_list(prefix));
            }
            ReprOwned::Cons(head, tail) => {
                let matched = match head.view() {
                    ReprView::Tuple(v) => v.len() >= n_int && v[n_int - 1].cmp_equiv_eq(&key),
                    _ => false,
                };
                if matched {
                    // Hit at position `prefix.len()`: rebuild prefix ++
                    // [new_tuple] ++ tail, reusing `tail` as the live suffix.
                    let mut rest = Term::cons(new_tuple, tail);
                    for p in prefix.into_iter().rev() {
                        rest = Term::cons(p, rest);
                    }
                    return Ok(rest);
                }
                prefix.push(head);
                cur = tail;
            }
            // Non-list / improper tail: OTP's `keystore2` hits no matching
            // clause -> function_clause.
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:keytake/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keytake/3`: remove and return the first matching tuple.
///
/// Returns `{value, Tuple, RestList}` if found, `false` otherwise.
///
/// # Errors
///
/// An invalid `N` or a non-list `List` raises `function_clause` (the
/// pure-Erlang head guard fails, or the inner recursion matches no clause),
/// not `badarg` (verified against OTP 29.0.1).
#[dreamvm_bif_macro::bif(module = "lists", name = "keytake", arity = 3, cost = 3)]
pub fn bif_keytake_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    // Pass 1: borrow-only scan to find the match position (or rule it out).
    // A non-list / improper tail raises function_clause exactly when OTP's
    // inner keytake/4 hits no matching clause.
    let Some(mp) = scan_first_key_match(&key, n_int, &list)? else {
        return Ok(false_term());
    };

    // Pass 2: rebuild RestList = prefix ++ tail_after_match. The input list
    // is owned by the BIF, so `into_repr_owned` consumes the cells we walk
    // past (no leak, no double-free). The suffix at position `mp` becomes
    // the tail of RestList as-is, with the cloned prefix prepended.
    let mut cur = list;
    let mut prefix: Vec<Term> = Vec::with_capacity(mp);
    for _ in 0..mp {
        let (head, tail) = match cur.into_repr_owned() {
            ReprOwned::Cons(h, t) => (h, t),
            // Pass 1 validated list shape and length > mp; fall back to
            // function_clause if the spine changed under us (defensive).
            _ => return Err(Exception::function_clause_no_interner()),
        };
        prefix.push(head);
        cur = tail;
    }
    let (matched, mut rest) = match cur.into_repr_owned() {
        ReprOwned::Cons(h, t) => (h, t),
        _ => return Err(Exception::function_clause_no_interner()),
    };
    // Prepend the prefix (in reverse) onto the live suffix.
    for p in prefix.into_iter().rev() {
        rest = Term::cons(p, rest);
    }
    Ok(Term::tuple(vec![value_atom_term(), matched, rest]))
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Borrow-only scan of the cons spine for the first tuple whose `n_int`th
/// element `==` `key` (BEAM `==` via `cmp_equiv_eq`). Returns the 0-based
/// position of the first match, or `None` if no tuple matches.
///
/// Non-tuple elements and tuples shorter than `n_int` are skipped: OTP's
/// `element(N, H) == Key` guard simply fails for them, falling through to the
/// `[H|...]` recursion clause. A non-list or improper tail raises
/// `function_clause`, since the callers are pure-Erlang functions whose inner
/// recursion (`keydelete3`/`keyreplace3`/`keytake/4`) matches no clause on a
/// non-cons/non-nil spine. Verified against OTP 29.0.1.
fn scan_first_key_match(key: &Term, n_int: usize, list: &Term) -> Result<Option<usize>, Exception> {
    let mut pos = 0;
    let mut cur: &Term = list;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(None),
            ReprView::Cons(elem, tail) => {
                let matched = match elem.view() {
                    ReprView::Tuple(v) => v.len() >= n_int && v[n_int - 1].cmp_equiv_eq(key),
                    _ => false,
                };
                if matched {
                    return Ok(Some(pos));
                }
                pos += 1;
                cur = tail;
            }
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

/// Pass 2 of the keydelete/keyreplace two-pass: consume `mp` cons cells of
/// `list` into a prefix `Vec`, then consume the (`mp`+1)th cons cell and return
/// its tail as the live suffix. The matched element at position `mp` is
/// dropped (callers either drop it, as `keydelete` does, or substitute
/// `new_tuple` before prepending the prefix, as `keyreplace` does).
///
/// `list` is owned by the BIF, so `into_repr_owned` consumes each cell walked
/// past (no leak, no double-free). The defensive `_ => function_clause` arms
/// fire only if the spine changed shape between the borrow-scan and this owned
/// walk, which cannot happen for a single-threaded owned `Term`.
fn split_at_owned(list: Term, mp: usize) -> Result<(Vec<Term>, Term), Exception> {
    let mut cur = list;
    let mut prefix: Vec<Term> = Vec::with_capacity(mp);
    for _ in 0..mp {
        let (head, tail) = match cur.into_repr_owned() {
            ReprOwned::Cons(h, t) => (h, t),
            _ => return Err(Exception::function_clause_no_interner()),
        };
        prefix.push(head);
        cur = tail;
    }
    let suffix = match cur.into_repr_owned() {
        ReprOwned::Cons(_, t) => t,
        _ => return Err(Exception::function_clause_no_interner()),
    };
    Ok((prefix, suffix))
}

/// Extract a valid 1-based tuple-key position from a `Term`.
///
/// Returns `Err(function_clause)` on failure: the callers (`keydelete/3`,
/// `keyreplace/4`, `keystore/4`, `keytake/3`) are pure-Erlang functions
/// whose head guards `when is_integer(N), N > 0` produce `function_clause`
/// (not `badarg`) when the guard fails. OTP 29.0.1 verified.
///
/// A *positive bignum* satisfies `is_integer(N), N > 0`, so it enters the
/// clause rather than failing the guard. The inner recursion's
/// `element(N, H) == Key` guard then fails for every element -- `element/2`
/// raises on an out-of-range index and a guard that raises simply fails -- so
/// the observable result is "no tuple matches". Every DREAM small integer is
/// i61-bounded, so a `BigInt` position necessarily exceeds BEAM's 2^24-1 tuple
/// arity ceiling; `usize::MAX` models "wider than any tuple" exactly, and the
/// `v.len() >= n_int` test at each call site short-circuits before the index.
///
/// Probed on the pinned OTP 29.0.1 with `N = 1 bsl 70`:
/// `lists:keydelete(a, N, [{a,1}])` is `[{a,1}]`,
/// `lists:keyreplace(a, N, [{a,1}], {b,2})` is `[{a,1}]`,
/// `lists:keystore(a, N, [{a,1}], {b,2})` is `[{a,1},{b,2}]`,
/// `lists:keytake(a, N, [{a,1}])` is `false`, and
/// `lists:keydelete(a, N, notalist)` is still `function_clause`.
fn extract_key_pos(n: &Term) -> Result<usize, Exception> {
    match n.view() {
        ReprView::Int(v) if v >= 1 => Ok(v as usize),
        ReprView::BigInt(v) if v.sign() == num_bigint::Sign::Plus => Ok(usize::MAX),
        _ => Err(Exception::function_clause_no_interner()),
    }
}

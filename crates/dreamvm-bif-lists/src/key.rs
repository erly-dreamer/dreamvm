//! Key-tuple operations: `keydelete/3`, `keyreplace/4`, `keystore/4`,
//! `keytake/3`.
//!
//! All key comparisons use `Term::cmp_equiv_eq` (BEAM `==` with numeric
//! coercion) per OTP source:
//! `erts/emulator/beam/erl_bif_lists.c` `key_element_matches` (~line 95):
//! `CMP_EQ(key, element)` where `CMP_EQ` is BEAM `==` (numeric coercion).
//! Switched from Rust `==` (which was =:=) in v0.4 A4 per post-mortem #3.
//!
//! ## Error class: function_clause, not badarg, on guard failure
//!
//! `keydelete/3`, `keyreplace/4`, `keystore/4`, `keytake/3` are pure-Erlang
//! functions in OTP (`lib/stdlib/src/lists.erl`). Each has a head guard like
//! `when is_integer(N), N > 0` (and keyreplace/keystore additionally check
//! `is_tuple(New)`). When the guard fails, NO clause matches, so OTP raises
//! `error:function_clause` -- NOT `badarg`. This crate's native Rust BIFs must
//! mirror that behaviour: `extract_key_pos` raises `function_clause` on an
//! invalid N, and the `NewTuple` checks raise `function_clause` on a non-tuple.
//!
//! Contrast with `keyfind/3`, `keysearch/3`, `keymember/3`: those ARE C BIFs
//! in `bif.tab` that raise `badarg` on invalid N. The pure-Erlang vs C
//! distinction determines the error class.
//!
//! Verified against OTP 29.0.1 (see `tests/newer_edge_differential.rs`).
//!
//! ## Perf: borrow-streamed rebuild (keydelete/keyreplace/keystore)
//!
//! These BIFs REBUILD the list, so the earlier shape materialized the whole
//! list via `term_to_vec` (cloning every head element into a `Vec`) before
//! scanning. The current shape mirrors the wave-1 `keytake/3` two-pass design:
//! a *borrow-only* scan (`view()`) locates the match (allocates nothing on a
//! miss), then a bounded *owned* pass (`into_repr_owned`) rebuilds only the
//! prefix up to the match, reusing the suffix-after-match verbatim as the tail.
//! A hit at position P pays P prefix clones + P cons cells, never N. A miss
//! for `keydelete`/`keyreplace` pays only the N-cell borrow walk and returns
//! the original list unchanged (OTP rebuilds cell-for-cell on a miss; the
//! returned value is identical, so this is observationally indistinguishable).
//! `keystore` on a miss must append, so it materializes the whole list (single
//! owned pass that finds the match or appends at `Nil`).

use dreamvm_error::Exception;
use dreamvm_term::{ReprOwned, ReprView, Term};

use crate::construction::{false_term, value_atom_term, vec_to_list};

// ---------------------------------------------------------------------------
// lists:keydelete/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keydelete/3` -- remove the first tuple with Nth element == Key.
///
/// OTP: `lib/stdlib/src/lists.erl:1413` `keydelete(K, N, L) when is_integer(N), N > 0`.
/// Returns the list with the first matching tuple removed. If no match,
/// returns the list unchanged.
///
/// Error class: invalid N or non-list L raises `function_clause` (pure-Erlang
/// head guard and inner recursion hit no matching clause). Not badarg.
/// Verified OTP 29.0.1: `lists:keydelete(a, 0, [...])` -> function_clause;
/// `lists:keydelete(a, 1, not_a_list)` -> function_clause.
///
/// Perf: two-pass over the cons spine (see the module-level note). Pass 1 is
/// borrow-only and allocates nothing; on a miss the original list is returned
/// unchanged. On a hit at position P, pass 2 rebuilds the P-element prefix and
/// reuses the suffix-after-match as the tail (P prefix clones + P cons cells,
/// never N).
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

/// `lists:keyreplace/4` -- replace the first tuple with Nth element == Key.
///
/// OTP: `lib/stdlib/src/lists.erl:1442`
/// `keyreplace(K, N, L, New) when is_integer(N), N > 0, is_tuple(New)`.
/// The `NewTuple` replaces the first matching tuple. If no match, returns
/// the list unchanged.
///
/// Error class: when the head guard fails (N <= 0, N not integer, or
/// NewTuple not a tuple), OTP raises `error:function_clause` because no
/// pure-Erlang clause matches. NOT badarg.
///
/// Perf: two-pass over the cons spine (see the module-level note). Pass 1 is
/// borrow-only; on a miss the original list is returned unchanged. On a hit
/// at position P, pass 2 rebuilds the P-element prefix, prepends `new_tuple`,
/// and reuses the suffix-after-match as the tail.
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

/// `lists:keystore/4` -- replace or append a tuple with Nth element == Key.
///
/// OTP: `lib/stdlib/src/lists.erl:1487`
/// `keystore(K, N, L, New) when is_integer(N), N > 0, is_tuple(New)`.
/// If found, replaces the first match with `NewTuple`. If not found,
/// appends `NewTuple`.
///
/// Error class: guard failure (N <= 0, N not integer, NewTuple not a tuple)
/// raises `error:function_clause`, not badarg (pure-Erlang head guard).
///
/// Perf: a single owned pass. Unlike `keydelete`/`keyreplace`, a miss MUST
/// append `NewTuple`, so the whole list is materialized on a miss regardless.
/// Folding the match-check into the owned walk avoids a redundant borrow-scan:
/// on a hit at position P the first P elements are already in `prefix` and the
/// live tail is reused (rebuild prefix ++ [new_tuple] ++ tail); on reaching
/// `Nil`, `prefix` holds every element and `new_tuple` is appended.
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

/// `lists:keytake/3` -- remove and return the first matching tuple.
///
/// OTP: `lib/stdlib/src/lists.erl:1456` `keytake(Key, N, L) when is_integer(N), N > 0`.
/// Returns `{value, Tuple, RestList}` if found; `false` otherwise.
///
/// Error class: invalid N or non-list L raises `function_clause` (pure-Erlang
/// head guard fails / inner recursion hits no matching clause). Not badarg.
/// Verified OTP 29.0.1: `lists:keytake(a, 0, [...])` -> function_clause;
/// `lists:keytake(a, 1, not_a_list)` -> function_clause.
///
/// Perf: two-pass over the cons spine. The first pass is *borrow-only*
/// (`view()`) via `scan_first_key_match` and locates the match position; on
/// miss it allocates nothing (the earlier `term_to_vec` cloned every element
/// into a Vec before scanning). The second pass walks the owned list via
/// `into_repr_owned` only up to the match, cloning the prefix and reusing the
/// suffix as the tail of `RestList` -- so a hit at position P pays P prefix
/// clones + the one matched-tuple clone, never N. Total work on miss is one
/// N-cell borrow walk; on hit it is N borrows + P clones + P cons cells.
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
/// `function_clause` -- the callers are pure-Erlang functions whose inner
/// recursion (`keydelete3`/`keyreplace3`/`keytake/4`) hits no matching clause
/// on a non-cons/non-nil spine. Verified against OTP 29.0.1.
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
/// its tail as the live suffix. The matched element at position `mp` is dropped
/// (callers either drop it -- `keydelete` -- or substitute `new_tuple` before
/// prepending the prefix -- `keyreplace`).
///
/// `list` is owned by the BIF, so `into_repr_owned` consumes each cell walked
/// past (no leak, no double-free). The defensive `_ => function_clause` arms
/// fire only if the spine changed shape between the borrow-scan and this owned
/// walk (cannot happen for a single-threaded owned `Term`; documented for
/// completeness).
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
fn extract_key_pos(n: &Term) -> Result<usize, Exception> {
    match n.view() {
        ReprView::Int(v) if v >= 1 => Ok(v as usize),
        _ => Err(Exception::function_clause_no_interner()),
    }
}

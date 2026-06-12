//! Key-tuple operations: `keydelete/3`, `keyreplace/4`, `keystore/4`,
//! `keytake/3`.
//!
//! All key comparisons use `Term::cmp_equiv_eq` (BEAM `==` with numeric
//! coercion) per OTP source:
//! `erts/emulator/beam/erl_bif_lists.c` `key_element_matches` (~line 95):
//! `CMP_EQ(key, element)` where `CMP_EQ` is BEAM `==` (numeric coercion).
//! Switched from Rust `==` (which was =:=) in v0.4 A4 per post-mortem #3.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::construction::{false_term, term_to_vec, value_atom_term, vec_to_list};

// ---------------------------------------------------------------------------
// lists:keydelete/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keydelete/3` -- remove the first tuple with Nth element == Key.
///
/// OTP: `lib/stdlib/src/lists.erl:1413` `keydelete(K, N, L) when is_integer(N), N > 0`.
/// Returns the list with the first matching tuple removed. If no match,
/// returns the list unchanged. Raises `badarg` on invalid N or non-list.
#[dreamvm_bif_macro::bif(module = "lists", name = "keydelete", arity = 3, cost = 3)]
pub fn bif_keydelete_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if let Some(pos) = elems.iter().position(|e| match e.view() {
        ReprView::Tuple(v) => v.len() >= n_int && v[n_int - 1].cmp_equiv_eq(&key),
        _ => false,
    }) {
        elems.remove(pos);
    }
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:keyreplace/4 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keyreplace/4` -- replace the first tuple with Nth element == Key.
///
/// OTP: `lib/stdlib/src/lists.erl:1442` `keyreplace(K, N, L, New) when
/// is_integer(N), N > 0, is_tuple(New)`.
/// The `NewTuple` replaces the first matching tuple. If no match, returns
/// the list unchanged. Raises `badarg` if N <= 0, N is not integer, or
/// `NewTuple` is not a tuple.
#[dreamvm_bif_macro::bif(module = "lists", name = "keyreplace", arity = 4, cost = 3)]
pub fn bif_keyreplace_4(
    key: Term,
    n: Term,
    list: Term,
    new_tuple: Term,
) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    if !matches!(new_tuple.view(), ReprView::Tuple(_)) {
        return Err(Exception::badarg_no_interner());
    }
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if let Some(pos) = elems.iter().position(|e| match e.view() {
        ReprView::Tuple(v) => v.len() >= n_int && v[n_int - 1].cmp_equiv_eq(&key),
        _ => false,
    }) {
        elems[pos] = new_tuple;
    }
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:keystore/4 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keystore/4` -- replace or append a tuple with Nth element == Key.
///
/// OTP: `lib/stdlib/src/lists.erl:1487` `keystore(K, N, L, New) when
/// is_integer(N), N > 0, is_tuple(New)`.
/// If found, replaces the first match with `NewTuple`. If not found,
/// appends `NewTuple`. Raises `badarg` on invalid arguments.
#[dreamvm_bif_macro::bif(module = "lists", name = "keystore", arity = 4, cost = 3)]
pub fn bif_keystore_4(key: Term, n: Term, list: Term, new_tuple: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    if !matches!(new_tuple.view(), ReprView::Tuple(_)) {
        return Err(Exception::badarg_no_interner());
    }
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if let Some(pos) = elems.iter().position(|e| match e.view() {
        ReprView::Tuple(v) => v.len() >= n_int && v[n_int - 1].cmp_equiv_eq(&key),
        _ => false,
    }) {
        elems[pos] = new_tuple;
    } else {
        elems.push(new_tuple);
    }
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:keytake/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:keytake/3` -- remove and return the first matching tuple.
///
/// OTP: `lib/stdlib/src/lists.erl:1476` `keytake(Key, N, L) when is_integer(N), N > 0`.
/// Returns `{value, Tuple, RestList}` if found; `false` otherwise.
/// Raises `badarg` on invalid N or non-list.
#[dreamvm_bif_macro::bif(module = "lists", name = "keytake", arity = 3, cost = 3)]
pub fn bif_keytake_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if let Some(pos) = elems.iter().position(|e| match e.view() {
        ReprView::Tuple(v) => v.len() >= n_int && v[n_int - 1].cmp_equiv_eq(&key),
        _ => false,
    }) {
        let found = elems.remove(pos);
        let rest = vec_to_list(elems);
        Ok(Term::tuple(vec![value_atom_term(), found, rest]))
    } else {
        Ok(false_term())
    }
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

fn extract_key_pos(n: &Term) -> Result<usize, Exception> {
    match n.view() {
        ReprView::Int(v) if v >= 1 => Ok(v as usize),
        _ => Err(Exception::badarg_no_interner()),
    }
}

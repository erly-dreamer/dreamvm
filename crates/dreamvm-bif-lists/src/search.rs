//! Search / lookup BIFs: `member/2`, `keyfind/3`, `keysearch/3`, `keymember/3`.
//!
//! All comparisons use `Term::cmp_equiv_eq` (BEAM `==` with numeric coercion).
//! OTP source: `erts/emulator/beam/erl_bif_lists.c` `lists_member_2` (~line 1108)
//! and `key_element_matches` (~line 95) use `CMP_EQ` (loose `==`).
//! Switched from Rust `==` (which was =:=) in v0.4 A4 per post-mortem #3.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::construction::{false_term, term_to_vec, true_term, value_atom_term};

// ---------------------------------------------------------------------------
// lists:member/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:member/2` -- return `true` if `Elem` is in `List`.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1108` `lists_member_2`.
/// Uses `==` (structural equality, BEAM `=:=`). Returns `true` or `false`.
/// Raises `badarg` if `List` is not a proper list.
///
/// BEAM `bif.tab` line 434: `bif lists:member/2`.
#[dreamvm_bif_macro::bif(module = "lists", name = "member", arity = 2, cost = 3)]
pub fn bif_member_2(elem: Term, list: Term) -> Result<Term, Exception> {
    let mut cur = list;
    loop {
        match cur.0 {
            Repr::Nil => return Ok(false_term()),
            Repr::Cons(cell) => {
                if cell.0.cmp_equiv_eq(&elem) {
                    return Ok(true_term());
                }
                cur = cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:keyfind/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keyfind/3` -- find the first tuple where element N equals Key.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1295` `lists_keyfind_3`.
/// N is 1-indexed. Returns the tuple if found, `false` otherwise.
/// Raises `badarg` if N < 1, N is not an integer, or `List` is not a
/// proper list of tuples.
///
/// BEAM `bif.tab` line 438: `bif lists:keyfind/3`.
#[dreamvm_bif_macro::bif(module = "lists", name = "keyfind", arity = 3, cost = 3)]
pub fn bif_keyfind_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        match &elem.0 {
            Repr::Tuple(v) if v.len() >= n_int => {
                if v[n_int - 1].cmp_equiv_eq(&key) {
                    return Ok(elem);
                }
            }
            Repr::Tuple(_) => {
                // Tuple is shorter than N; skip (OTP behaviour: just continue).
            }
            _ => {
                // Non-tuple element; OTP raises badarg.
                return Err(Exception::badarg_no_interner());
            }
        }
    }
    Ok(false_term())
}

// ---------------------------------------------------------------------------
// lists:keysearch/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keysearch/3` -- find tuple by key; return `{value, Tuple}` or `false`.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1280` `lists_keysearch_3`.
/// Like `keyfind/3` but wraps the result in `{value, Tuple}`.
/// N is 1-indexed. Raises `badarg` on invalid arguments.
///
/// BEAM `bif.tab` line 437: `bif lists:keysearch/3`.
#[dreamvm_bif_macro::bif(module = "lists", name = "keysearch", arity = 3, cost = 3)]
pub fn bif_keysearch_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        match &elem.0 {
            Repr::Tuple(v) if v.len() >= n_int => {
                if v[n_int - 1].cmp_equiv_eq(&key) {
                    let result = Term(Repr::Tuple(vec![value_atom_term(), elem]));
                    return Ok(result);
                }
            }
            Repr::Tuple(_) => {}
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(false_term())
}

// ---------------------------------------------------------------------------
// lists:keymember/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keymember/3` -- return `true` if any tuple's Nth element equals Key.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1266` `lists_keymember_3`.
/// N is 1-indexed. Returns `true` or `false`. Raises `badarg` on invalid args.
///
/// BEAM `bif.tab` line 436: `bif lists:keymember/3`.
#[dreamvm_bif_macro::bif(module = "lists", name = "keymember", arity = 3, cost = 3)]
pub fn bif_keymember_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        match &elem.0 {
            Repr::Tuple(v) if v.len() >= n_int => {
                if v[n_int - 1].cmp_equiv_eq(&key) {
                    return Ok(true_term());
                }
            }
            Repr::Tuple(_) => {}
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(false_term())
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Extract a valid 1-based tuple-key position from a `Term`.
///
/// Validates that `n` is a positive integer. Returns `Err(badarg)` otherwise.
fn extract_key_pos(n: &Term) -> Result<usize, Exception> {
    match n.0 {
        Repr::Int(v) if v >= 1 => Ok(v as usize),
        _ => Err(Exception::badarg_no_interner()),
    }
}

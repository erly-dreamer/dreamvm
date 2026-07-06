//! Search / lookup BIFs: `member/2`, `keyfind/3`, `keysearch/3`, `keymember/3`.
//!
//! `member/2` compares with BEAM `=:=` (exact equality): OTP
//! `erts/emulator/beam/erl_bif_lists.c:1132` uses `(item == term) ||
//! (non_immed_key && eq(item, term))`, and `eq()`
//! (`erts/emulator/beam/utils.c:1125`) is exact term equality that does NOT
//! coerce int vs float. So `member(1, [1.0])` and `member(1.0, [1])` are both
//! `false`. The `non_immed_key` branch is a performance shortcut (immediate
//! keys need only pointer equality); it does not change the result. We model
//! `=:=` with Rust `PartialEq` on `Term`.
//!
//! The key family (`keyfind/3`, `keysearch/3`, `keymember/3`) compares the key
//! with BEAM `==` (numeric coercion): OTP `erl_bif_lists.c:1369` uses `CMP_EQ`
//! (`erts_cmp(.., exact=0)`), so those use `Term::cmp_equiv_eq`. Verified
//! against OTP 28.3: `lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}`.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::construction::{false_term, true_term, value_atom_term};

// ---------------------------------------------------------------------------
// lists:member/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:member/2` -- return `true` if `Elem` is in `List`.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1108` `lists_member_2`. Compares
/// with BEAM `=:=` (exact equality, no int/float coercion) -- see the
/// module-level doc. Returns `true` or `false`. Raises `badarg` if `List` is
/// not a proper list.
///
/// BEAM `bif.tab` line 434: `bif lists:member/2`.
///
/// Cost is size-proportional (K3 Gap B): OTP `lists_member_2`
/// (`erl_bif_lists.c:1115,1129`) walks at most `16 * reds_left` cells and
/// traps (`BIF_TRAP2`) when it runs out, returning the consumed reductions as
/// `reds_left - max_iter/16` -- i.e. ~1 reduction per 16 cells scanned. The
/// scanned list is the second argument, so `len(arg2) / 16` is the cost
/// (a worst-case bound: a hit short-circuits, which OTP also charges less for).
///
/// Perf: walks the cons spine by *borrow* (`view()`) rather than
/// `into_repr_owned()`. The two converge on the pool path (both pair a per-cell
/// read with an eventual free); the win is on the arena path, where
/// `into_repr_owned` deep-clones each head and `view()` is a word borrow.
/// Either way no per-element allocation; the list spine drops at function exit.
#[dreamvm_bif_macro::bif(module = "lists", name = "member", arity = 2, cost = "len(arg2) / 16")]
pub fn bif_member_2(elem: Term, list: Term) -> Result<Term, Exception> {
    let mut cur: &Term = &list;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(false_term()),
            ReprView::Cons(head, tail) => {
                // BEAM `=:=` (exact): Rust `PartialEq` on `Term` is `=:=`.
                if head == &elem {
                    return Ok(true_term());
                }
                cur = tail;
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
/// Raises `badarg` if N < 1, N is not an integer, or `List` is an
/// improper list.
///
/// Non-tuple elements in the list are skipped silently: OTP's C loop
/// checks `if (is_tuple(term))` and only processes tuples; non-tuples
/// are ignored.  Badarg fires only when the list tail is not nil
/// (improper list), which `term_to_vec` already enforces via `None`.
///
/// OTP source: `erts/emulator/beam/erl_bif_lists.c:1302` (`keyfind`):
/// the inner loop body is `if (is_tuple(term)) { ... }` -- no else branch,
/// non-tuples are silently skipped.  Badarg is at line 1377:
/// `if (is_not_nil(List)) { BIF_ERROR(p, BADARG); }`.
///
/// BEAM `bif.tab` line 438: `bif lists:keyfind/3`.
///
/// Perf: streams the cons spine by *borrow* (`view()`) and tests each tuple
/// in place, returning the first match. The earlier shape called
/// `term_to_vec(&list)` which materialised a `Vec<Term>` (cloning every
/// tuple head) before scanning -- an early match still paid the full O(n)
/// head-clone + Vec push. The streaming scan pays only for the cells it
/// visits before the match; a miss still walks N but never allocates a Vec
/// or clones a head.
#[dreamvm_bif_macro::bif(module = "lists", name = "keyfind", arity = 3, cost = 3)]
pub fn bif_keyfind_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let mut cur: &Term = &list;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(false_term()),
            ReprView::Cons(elem, tail) => {
                match elem.view() {
                    ReprView::Tuple(v) if v.len() >= n_int => {
                        if v[n_int - 1].cmp_equiv_eq(&key) {
                            // Match: clone the tuple on the way out. This is
                            // the only allocation in the happy path; a miss
                            // never pays it.
                            return Ok(elem.clone());
                        }
                    }
                    // Tuple shorter than N, or non-tuple element: skip silently.
                    // OTP's C implementation only processes `is_tuple(term)`
                    // elements and ignores everything else without raising.
                    _ => {}
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:keysearch/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keysearch/3` -- find tuple by key; return `{value, Tuple}` or `false`.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1280` `lists_keysearch_3`.
/// Like `keyfind/3` but wraps the result in `{value, Tuple}`.
/// N is 1-indexed. Non-tuple elements are skipped silently (same as
/// `keyfind/3`; see its doc for the OTP source reference).
///
/// BEAM `bif.tab` line 437: `bif lists:keysearch/3`.
///
/// Perf: streaming borrow scan, same shape as `keyfind/3` above -- no Vec
/// materialised, no head cloned before the match.
#[dreamvm_bif_macro::bif(module = "lists", name = "keysearch", arity = 3, cost = 3)]
pub fn bif_keysearch_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let mut cur: &Term = &list;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(false_term()),
            ReprView::Cons(elem, tail) => {
                match elem.view() {
                    ReprView::Tuple(v) if v.len() >= n_int => {
                        if v[n_int - 1].cmp_equiv_eq(&key) {
                            let result = Term::tuple(vec![value_atom_term(), elem.clone()]);
                            return Ok(result);
                        }
                    }
                    // Non-tuple or short tuple: skip silently (OTP behaviour).
                    _ => {}
                }
                cur = tail;
            }
            // Reuse keyfind's badarg-on-non-list contract (it is the same
            // OTP BIF class). keysearch/3 raises badarg on a non-list / improper
            // tail for parity with keyfind/3 (both are erts C BIFs).
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:keymember/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keymember/3` -- return `true` if any tuple's Nth element equals Key.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1266` `lists_keymember_3`.
/// N is 1-indexed. Returns `true` or `false`. Non-tuple elements are
/// skipped silently (same as `keyfind/3`; see its doc for the OTP source).
///
/// BEAM `bif.tab` line 436: `bif lists:keymember/3`.
///
/// Perf: streaming borrow scan, same shape as `keyfind/3` above. Cleanest
/// win of the family: keymember returns a boolean, so no per-match
/// allocation at all -- the entire scan is borrow-only.
#[dreamvm_bif_macro::bif(module = "lists", name = "keymember", arity = 3, cost = 3)]
pub fn bif_keymember_3(key: Term, n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = extract_key_pos(&n)?;
    let mut cur: &Term = &list;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(false_term()),
            ReprView::Cons(elem, tail) => {
                match elem.view() {
                    ReprView::Tuple(v) if v.len() >= n_int => {
                        if v[n_int - 1].cmp_equiv_eq(&key) {
                            return Ok(true_term());
                        }
                    }
                    // Non-tuple or short tuple: skip silently (OTP behaviour).
                    _ => {}
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Extract a valid 1-based tuple-key position from a `Term`.
///
/// Validates that `n` is a positive integer. Returns `Err(badarg)` otherwise.
fn extract_key_pos(n: &Term) -> Result<usize, Exception> {
    match n.view() {
        ReprView::Int(v) if v >= 1 => Ok(v as usize),
        _ => Err(Exception::badarg_no_interner()),
    }
}

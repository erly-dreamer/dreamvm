//! `erts_debug:flat_size/1` + `erts_debug:size/1` BIFs.
//!
//! BEAM-internal term-size calculators. `size/1` returns the size in BEAM
//! heap words (accounting for sharing); `flat_size/1` returns the size as
//! if the term were not shared (flattened).
//!
//! DREAM's in-memory representation does not match BEAM's `Eterm` word
//! layout, so the exact word counts diverge. The BEAM-faithful contract is
//! "a finite non-negative integer" reported consistently across runs; many
//! BEAM tools use these values comparatively (smaller vs larger). We
//! return an approximation derived from the `Repr` tree:
//!
//! - Int / Atom / SmallPid / SmallRef / Float / Nil: 1 word.
//! - Tuple of N: 2 + N + sum of element flat sizes (header + arity + body).
//! - Cons: 2 + flat_size(head) + flat_size(tail).
//! - Map (SortedMap / HamtMap): 4 + sum of {Key, Val} flat sizes per entry.
//! - Binary: 4 + ceil(bytes / 8) words (header + data).
//! - BigInt: 3 + ceil(bits / 64) (rough; actual BEAM bignum layout).
//!
//! OTP source:
//! - `erts/preloaded/src/erts_debug.erl::flat_size/1` + `size/1`.
//! - `erts/emulator/beam/erl_debug.c::erts_debug_flat_size_1`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use num_bigint::BigInt as NumBigInt;
use num_traits::Signed;

use dreamvm_bif_macro::bif;

fn term_word_size(t: &Term) -> i64 {
    match &t.0 {
        Repr::Int(_) => 1,
        Repr::BigInt(b) => bigint_word_size(b),
        Repr::Float(_) => 2, // boxed float = header + 64-bit double
        Repr::Atom(_) => 1,
        Repr::Nil => 1,
        Repr::Pid(_) => 1,
        Repr::Port(_) => 1,
        Repr::Ref(_) => 1,
        Repr::Fun(_) => 4, // header + module + index + env_ptr (rough)
        Repr::Tuple(elems) => {
            // Header + arity + body sizes.
            let body: i64 = elems.iter().map(term_word_size).sum();
            2 + body
        }
        Repr::Cons(cell) => {
            // 2 words for the cons cell, plus the contents flat-sized.
            2 + term_word_size(&cell.0) + term_word_size(&cell.1)
        }
        Repr::Map(sm) => {
            // Header + flatmap arity + keys arity + body sizes.
            let body: i64 = sm
                .as_slice()
                .iter()
                .map(|(k, v)| term_word_size(k) + term_word_size(v))
                .sum();
            4 + body
        }
        Repr::HamtMap(hm) => {
            let body: i64 = hm
                .iter()
                .map(|(k, v)| term_word_size(k) + term_word_size(v))
                .sum();
            4 + body
        }
        Repr::Binary(b) => {
            // Header + data words.
            4 + (b.len() as i64).saturating_add(7) / 8
        }
        Repr::Resource(_) => 3,
        // BEAM-internal transient terms (in-progress bs_match contexts,
        // NON_VALUE sentinel). Not user-observable from the runtime; treat
        // as 1 word for the calc.
        _ => 1,
    }
}

/// Words to encode a bignum: rough approximation of BEAM's layout.
fn bigint_word_size(b: &NumBigInt) -> i64 {
    let bits = b.abs().bits().max(1);
    3 + (bits as i64).saturating_add(63) / 64
}

/// `erts_debug:flat_size/1(Term)` -- size in heap words as if not shared.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_flat_size_1`.
#[bif(module = "erts_debug", name = "flat_size", arity = 1, cost = 1)]
pub fn bif_erts_debug_flat_size_1(term: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Int(term_word_size(&term))))
}

/// `erts_debug:size/1(Term)` -- size in heap words accounting for sharing.
///
/// DREAM does not share term subtrees structurally, so this returns the
/// same value as `flat_size/1`. BEAM-faithful: any tool comparing the two
/// will see equal values, which is the right answer for non-shared terms.
///
/// OTP source: `erts/emulator/beam/erl_debug.c::erts_debug_size_1`.
#[bif(module = "erts_debug", name = "size", arity = 1, cost = 1)]
pub fn bif_erts_debug_size_1(term: Term) -> Result<Term, Exception> {
    Ok(Term(Repr::Int(term_word_size(&term))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_size_small_int_is_one_word() {
        let res = bif_erts_debug_flat_size_1_inner(Term(Repr::Int(42))).unwrap();
        assert!(matches!(res.0, Repr::Int(1)));
    }

    #[test]
    fn flat_size_nil_is_one_word() {
        let res = bif_erts_debug_flat_size_1_inner(Term(Repr::Nil)).unwrap();
        assert!(matches!(res.0, Repr::Int(1)));
    }

    #[test]
    fn flat_size_tuple_of_two_ints_is_four() {
        // Tuple header (2) + 2 int words = 4
        let t = Term(Repr::Tuple(vec![Term(Repr::Int(1)), Term(Repr::Int(2))]));
        let res = bif_erts_debug_flat_size_1_inner(t).unwrap();
        assert!(matches!(res.0, Repr::Int(4)));
    }

    #[test]
    fn flat_size_proper_list_of_three() {
        // [1,2,3] = cons + 1 + cons + 1 + cons + 1 + nil = 2+1+2+1+2+1+1 = 10
        let l = Term(Repr::Cons(Box::new((
            Term(Repr::Int(1)),
            Term(Repr::Cons(Box::new((
                Term(Repr::Int(2)),
                Term(Repr::Cons(Box::new((Term(Repr::Int(3)), Term(Repr::Nil))))),
            )))),
        ))));
        let res = bif_erts_debug_flat_size_1_inner(l).unwrap();
        assert!(matches!(res.0, Repr::Int(10)));
    }

    #[test]
    fn size_returns_same_as_flat_size() {
        let t = Term(Repr::Tuple(vec![
            Term(Repr::Int(1)),
            Term(Repr::Binary(b"hello".to_vec())),
        ]));
        let flat = bif_erts_debug_flat_size_1_inner(t.clone()).unwrap();
        let sized = bif_erts_debug_size_1_inner(t).unwrap();
        assert_eq!(flat, sized);
    }
}

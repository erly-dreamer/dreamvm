//! Structural identity between ETF terms: whether two wire terms are
//! the same Erlang term, compared recursively through compound values.
//! This is identity, not order: [`compare_terms_exact`](crate::compare_terms_exact)
//! answers OTP's ordering questions, where local funs compare by their
//! entry's legacy `old_uniq` and an integer equals a float of the same
//! value in standard order. Identity is the shared comparator in
//! [`CompareMode::Identity`](crate::order::CompareMode) and follows the
//! pinned OTP `eq` in `erts/emulator/beam/utils.c`:
//!
//! - integers and floats are different types (`1` is not `=:=` `1.0`);
//!   floats compare bit-exactly (`eq`'s `FLOAT_SUBTAG` branch compares
//!   the raw `fdw` words, so `0.0` is not `=:=` `-0.0`);
//! - a local fun (`NEW_FUN_EXT`) is `=:=` another iff both decode to the
//!   same fun-table entry (`eq`'s `FUN_SUBTAG` branch compares entry
//!   pointers, then free-variable count and the captures recursively).
//!   Entries are keyed by `(module, index, arity, uniq)`
//!   (`erl_fun.c` `fun_cmp`), so the wire's legacy `old_index`, `old_uniq`,
//!   and creator pid are not identity: decoding into an existing
//!   fun-table entry re-encodes that entry's stored legacy fields, while
//!   a fresh stub entry keeps the wire's (`external.c`, the NEW_FUN_EXT
//!   decode/encode paths);
//! - list spellings that denote the same term compare identically: a
//!   zero-element list segment is its tail (an empty segment with a nil
//!   tail encodes as `NIL_EXT`, i.e. `[]` = `Term::Nil`);
//! - binaries and bit binaries are `=:=` iff their bit contents match
//!   (`<<1:8>> =:= <<1>>`): `eq` compares bitstrings by bit length and
//!   content, not by wire tag;
//! - maps match as unordered sets of `(key, value)` pairs: equal size,
//!   and every pair in one map pairs with an identical key and an
//!   identical value in the other. This is deliberately the
//!   transport-level identity rather than a live node's hashmap `=:=`:
//!   OTP's `eq` compares hashmaps structurally (the `MAP_SUBTAG` branch
//!   positionally compares header hashes and node arrays), so a
//!   collision node's layout -- an insertion-order-dependent
//!   implementation detail -- can make two pair-identical maps compare
//!   apart inside one node, while a map arriving over ETF
//!   re-materializes at the receiver. Structural pair identity is what
//!   a genuine `process_info` echo must satisfy;
//!
//! Like the ordering comparators, the identity comparison is iterative:
//! compound children wait on an explicit frame stack, so deeply nested
//! terms do not recurse.

use core::cmp::Ordering;

use crate::term::Term;

/// Whether `a` and `b` are the same structural ETF term.
///
/// Term-by-term identity following OTP's `eq` where the wire fixes the
/// answer -- exact numbers, fun-table `(module, index, arity, uniq)`
/// closure identity, bit contents, empty list segments as their tails
/// -- with maps matched as unordered sets of `(key, value)` pairs
/// (transport-level identity rather than a live node's
/// collision-order-sensitive hashmap `=:=`; see the module docs).
///
/// ```
/// use erly_etf::{Term, terms_identical};
/// use erly_symbols::Atom;
///
/// assert!(terms_identical(&Term::SmallInteger(1), &Term::SmallInteger(1)));
/// assert!(!terms_identical(&Term::SmallInteger(1), &Term::Integer(1 << 30)));
/// assert!(terms_identical(&Term::Nil, &Term::List {
///     elements: Vec::new(),
///     tail: Box::new(Term::Nil),
/// }));
/// assert!(terms_identical(
///     &Term::Atom(Atom::known("a")),
///     &Term::Atom(Atom::known("a"))
/// ));
/// ```
pub fn terms_identical(a: &Term, b: &Term) -> bool {
    crate::order::compare_terms_identity(a, b) == Ordering::Equal
}

/// Whether two terms are identical as wire map keys for `MAP_EXT`
/// duplicate-key admission: [`terms_identical`], except that hashmap
/// comparison sorts pairs with a comparator that ignores fun `uniq`,
/// so ordinary keys canonicalize regardless of wire rotation while
/// distinct closures of one clause keep their wire relative order
/// (flatmaps canonicalize entirely).
pub(crate) fn terms_wire_key_identical(a: &Term, b: &Term) -> bool {
    crate::order::compare_terms_wire_key_identity(a, b) == Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{BigInt, BitBinary, EtfFloat, NewFun, Sign};
    use Term::*;
    use alloc::boxed::Box;
    use alloc::vec;
    use alloc::vec::Vec;
    use erly_symbols::Atom;

    fn atom(s: &str) -> Term {
        Atom(Atom::known(s))
    }

    fn float(v: f64) -> Term {
        Float(EtfFloat::try_from(v).unwrap())
    }

    fn proper(elements: Vec<Term>) -> Term {
        List {
            elements,
            tail: Box::new(Nil),
        }
    }

    fn closure(uniq0: u8, arity: u8, old_uniq: i32) -> Term {
        NewFun(Box::new(NewFun {
            size: 90,
            arity,
            uniq: [
                uniq0, 2, 86, 92, 76, 13, 141, 87, 222, 139, 217, 207, 236, 252, 27, 140,
            ],
            index: 0,
            module: Atom::known("m"),
            old_index: 0,
            old_uniq,
            pid: erly_symbols::Pid::new(Atom::known("nonode@nohost"), 0, 0, 0),
            free_vars: vec![SmallInteger(7)],
        }))
    }

    #[test]
    fn numbers_are_identity_typed() {
        assert!(terms_identical(&SmallInteger(1), &SmallInteger(1)));
        assert!(terms_identical(&SmallInteger(1), &Integer(1)));
        assert!(!terms_identical(&SmallInteger(1), &float(1.0)));
        assert!(!terms_identical(&float(0.0), &float(-0.0)));
        assert!(terms_identical(&float(0.0), &float(0.0)));
        assert!(!terms_identical(&float(-1.0), &Integer(-1)));
        // Big/small spellings of one value are the same integer.
        let big_one = BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1],
        });
        assert!(terms_identical(&SmallInteger(1), &big_one));
        let big_minus_one = BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![1],
        });
        assert!(!terms_identical(&big_one, &big_minus_one));
    }

    #[test]
    fn empty_segments_are_nil() {
        let empty_segment = List {
            elements: Vec::new(),
            tail: Box::new(Nil),
        };
        assert!(terms_identical(&Nil, &empty_segment));
        let prefix = List {
            elements: Vec::new(),
            tail: Box::new(proper(vec![SmallInteger(1)])),
        };
        assert!(terms_identical(&prefix, &proper(vec![SmallInteger(1)])));
        assert!(!terms_identical(
            &empty_segment,
            &proper(vec![SmallInteger(1)])
        ));
    }

    #[test]
    fn bitstrings_by_bit_content() {
        assert!(terms_identical(&Binary(vec![1]), &Binary(vec![1])));
        let bit_full = BitBinary(BitBinary::new(vec![1], 8).unwrap());
        assert!(terms_identical(&Binary(vec![1]), &bit_full));
        let bit_partial = BitBinary(BitBinary::new(vec![0b1000_0000], 1).unwrap());
        assert!(!terms_identical(&Binary(vec![1]), &bit_partial));
    }

    #[test]
    fn closures_by_fun_table_identity() {
        assert!(terms_identical(&closure(0xC9, 1, 7), &closure(0xC9, 1, 7)));
        // Legacy spellings differ, identity does not.
        assert!(terms_identical(&closure(0xC9, 1, 7), &closure(0xC9, 1, 9)));
        // A different entry in any identity field is a different fun.
        assert!(!terms_identical(&closure(0xC9, 1, 7), &closure(0xCA, 1, 7)));
        assert!(!terms_identical(&closure(0xC9, 1, 7), &closure(0xC9, 2, 7)));
        // Ordering separates on the legacy field, identity does not.
        assert_ne!(
            crate::compare_terms_exact(&closure(0xC9, 1, 7), &closure(0xC9, 1, 9)),
            Ordering::Equal
        );
        assert!(terms_identical(&closure(0xC9, 1, 7), &closure(0xC9, 1, 9)));
    }

    #[test]
    fn maps_are_unordered_and_key_typed() {
        let a = Map(vec![
            (SmallInteger(1), atom("x")),
            (SmallInteger(2), atom("y")),
        ]);
        let b = Map(vec![
            (SmallInteger(2), atom("y")),
            (SmallInteger(1), atom("x")),
        ]);
        assert!(terms_identical(&a, &b));
        let float_key = Map(vec![(float(1.0), atom("x")), (SmallInteger(2), atom("y"))]);
        assert!(!terms_identical(&a, &float_key));
        let value_diff = Map(vec![
            (SmallInteger(1), atom("z")),
            (SmallInteger(2), atom("y")),
        ]);
        assert!(!terms_identical(&a, &value_diff));
        assert!(terms_identical(&Map(Vec::new()), &Map(Vec::new())));
        assert!(!terms_identical(&Map(Vec::new()), &a));
    }

    #[test]
    fn maps_with_closure_keys_match_by_identity() {
        // Two funs standard ordering cannot separate as keys (same module,
        // index, and legacy `old_uniq`; different `uniq`): identity still
        // decides, in either key order.
        let x = Map(vec![
            (closure(0xC9, 1, 7), atom("a")),
            (closure(0xCA, 1, 7), atom("b")),
        ]);
        let y = Map(vec![
            (closure(0xCA, 1, 7), atom("b")),
            (closure(0xC9, 1, 7), atom("a")),
        ]);
        assert!(terms_identical(&x, &y));
        let z = Map(vec![
            (closure(0xC9, 1, 7), atom("b")),
            (closure(0xCA, 1, 7), atom("a")),
        ]);
        assert!(!terms_identical(&x, &z));
    }

    #[test]
    fn maps_align_legacy_normalized_closure_keys() {
        // The node re-encodes a fun from its fun-table entry, so a map key
        // fun may echo with different legacy `old_index`/`old_uniq`
        // spellings. The maps are still `=:=`.
        let x = Map(vec![(closure(0xC9, 1, 7), atom("a"))]);
        let y = Map(vec![(closure(0xC9, 1, 9), atom("a"))]);
        assert!(terms_identical(&x, &y));
        // A flipped `uniq` byte is a different fun and a different map.
        let z = Map(vec![(closure(0xCA, 1, 9), atom("a"))]);
        assert!(!terms_identical(&x, &z));
    }

    #[test]
    fn compounds_and_improper_tails() {
        let improper = List {
            elements: vec![SmallInteger(1)],
            tail: Box::new(SmallInteger(2)),
        };
        assert!(terms_identical(&improper, &improper));
        let other = List {
            elements: vec![SmallInteger(1)],
            tail: Box::new(SmallInteger(3)),
        };
        assert!(!terms_identical(&improper, &other));
        assert!(terms_identical(
            &Tuple(vec![Nil, atom("a")]),
            &Tuple(vec![
                List {
                    elements: Vec::new(),
                    tail: Box::new(Nil)
                },
                atom("a")
            ])
        ));
    }

    #[test]
    fn deeply_nested_compounds_stay_iterative() {
        fn nested(term: Term, depth: usize) -> Term {
            let mut term = term;
            for _ in 0..depth {
                term = Tuple(vec![term]);
            }
            term
        }
        let a = nested(proper(vec![SmallInteger(1)]), 20_000);
        let b = nested(proper(vec![SmallInteger(1)]), 20_000);
        let c = nested(proper(vec![SmallInteger(2)]), 20_000);
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                assert!(terms_identical(&a, &b));
                assert!(!terms_identical(&a, &c));
            })
            .expect("spawn small-stack identity")
            .join()
            .expect("small-stack identity completes");
    }
}

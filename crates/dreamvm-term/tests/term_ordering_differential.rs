//! Differential term-ordering battery against OTP 29.0.5.
//!
//! BEAM term ordering underpins `<`, `>`, `=<`, `>=`, `==`, `/=`, `=:=`,
//! `=/=`, `lists:sort/1`, `lists:max/min`, `erlang:max/2` / `min/2`,
//! ordered_set ETS, and map key ordering. A single wrong comparison is a
//! pervasive silent divergence, so the expected orders below are pinned from
//! the `mise.toml`-pinned OTP (erl 29.0.5) via escript oracles -- not from
//! memory.
//!
//! The canonical order (OTP `erts/emulator/beam/utils.c` `erts_cmp` /
//! `compare_terms`):
//!
//! ```text
//! number < atom < reference < fun < port < pid < tuple < map < nil
//!        < list < bitstring
//! ```
//!
//! These vectors complement `term_ordering_property.rs` (algebraic order
//! invariants) and `map_sort_invariant.rs` (map-specific) with concrete,
//! oracle-pinned cross-type and numeric-subtlety cases.

use std::cmp::Ordering;
use std::sync::Arc;

use dreamvm_term::{Pid, Port, Ref, ReprView, Term};
use num_bigint::BigInt as NumBigInt;

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    Term::atom(name.parse::<erly_symbols::Atom>().expect("valid atom"))
}

fn bigint(s: &str) -> Term {
    Term::bigint(s.parse::<NumBigInt>().expect("valid bigint"))
}

fn pid(node: &str, id: u32, serial: u32, creation: u32) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    Term::from(Pid::external(erly_symbols::Pid::new(
        node_atom, id, serial, creation,
    )))
}

fn reference(node: &str, creation: u32, ids: &[u32]) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    Term::from(Ref::external(
        erly_symbols::Ref::new(node_atom, creation, ids).expect("valid ref"),
    ))
}

fn port(node: &str, id: u64, creation: u32) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    Term::from(Port::external(erly_symbols::Port::new(
        node_atom, id, creation,
    )))
}

/// Build `<<Value:Bits>>` the way Erlang does: the integer `value` packed
/// right-aligned into `bits` significant bits, stored MSB-first. For example
/// `<<1:3>>` is the bit sequence `001`, i.e. byte `0b0010_0000` with len 3.
fn int_bits(value: u64, bits_len: u64) -> Term {
    assert!(
        (1..=8).contains(&bits_len),
        "helper covers a single tail byte"
    );
    let byte = (value << (8 - bits_len)) as u8;
    Term::bitstring(Arc::from(vec![byte]), 0, bits_len)
}

// ---------------------------------------------------------------------------
// Canonical cross-type sort
// ---------------------------------------------------------------------------

/// OTP-pinned canonical cross-type order, in the EXACT (`CMP_TERM`) order that
/// `Ord::cmp` implements.
///
/// The oracle is `erts_internal:cmp_term/2`, not `lists:sort/1`: `lists:sort`
/// sorts with `=<`, the ARITHMETIC order, and the two disagree on exactly the
/// numbers at the head of this ladder. Asserting a `lists:sort` golden against
/// `Ord::cmp` is what previously hid a real defect -- DREAM interleaved
/// integers and floats by value in the exact order, where OTP segregates them
/// by type. `Ord::cmp` is what governs map key storage and the
/// `term_to_binary` canonical form, so it is the order worth pinning here; the
/// arithmetic ladder is pinned separately in `ord_oracle.rs`.
///
/// Oracle (escript, erl 29.0.5):
/// `lists:sort(fun(A,B) -> erts_internal:cmp_term(A,B) =< 0 end, All)` over one
/// representative of every rank produced exactly this order:
///
/// ```text
///   -5
///   1
///   2
///   1000000000000000000000000     (all integers, ascending, THEN floats)
///   1.0
///   2.5
///   ''           (atoms, then)
///   an_atom
///   zzz
///   #Ref<...>
///   #Port<...>
///   <pid>
///   {}  {1}  {1,2}
///   #{a => 1}
///   []
///   [1|2]  [1,2,3]
///   <<>>  <<1,2,3>>  <<1:3>>
/// ```
///
/// Identity terms (ref / port / pid) keep a single node and fixed ids so the
/// vector is deterministic; their *relative rank* (ref < port < pid) is
/// what this asserts, matching the oracle.
#[test]
fn canonical_cross_type_sort_matches_otp() {
    // Built deliberately OUT of order; sorting must reproduce the oracle order.
    let terms = vec![
        int_bits(1, 3), // <<1:3>>
        Term::tuple(vec![Term::int(1), Term::int(2)]),
        atom("zzz"),
        Term::cons(Term::int(1), Term::int(2)), // [1|2]
        Term::float(2.5),
        port("nonode@nohost", 0, 0),
        Term::int(2),
        reference("nonode@nohost", 0, &[1, 2, 3]),
        Term::nil(),
        Term::float(1.0),
        bigint("1000000000000000000000000"),
        atom(""),
        Term::binary(vec![]), // <<>>
        Term::int(-5),
        pid("nonode@nohost", 10, 0, 0),
        Term::map_from_pairs(vec![(atom("a"), Term::int(1))]),
        Term::tuple(vec![]),
        Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        ), // [1,2,3]
        atom("an_atom"),
        Term::int(1),
        Term::binary(vec![1, 2, 3]), // <<1,2,3>>
        Term::tuple(vec![Term::int(1)]),
    ];

    let mut sorted = terms.clone();
    sorted.sort();

    // The oracle order, expressed as ranks each input must land in. We assert
    // the rank sequence rather than rebuilding identical term values, so the
    // test reads as "this is the order OTP produced".
    let expected = vec![
        // Numbers: the EXACT order segregates by type, so ALL integers
        // (ascending, smalls and bignums together) precede ALL floats.
        Term::int(-5),
        Term::int(1),
        Term::int(2),
        bigint("1000000000000000000000000"),
        Term::float(1.0),
        Term::float(2.5),
        atom(""),
        atom("an_atom"),
        atom("zzz"),
        reference("nonode@nohost", 0, &[1, 2, 3]),
        port("nonode@nohost", 0, 0),
        pid("nonode@nohost", 10, 0, 0),
        Term::tuple(vec![]),
        Term::tuple(vec![Term::int(1)]),
        Term::tuple(vec![Term::int(1), Term::int(2)]),
        Term::map_from_pairs(vec![(atom("a"), Term::int(1))]),
        Term::nil(),
        Term::cons(Term::int(1), Term::int(2)), // [1|2]
        Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        ), // [1,2,3]
        Term::binary(vec![]),
        Term::binary(vec![1, 2, 3]),
        int_bits(1, 3),
    ];

    assert_eq!(
        sorted, expected,
        "DREAM exact term order must match the OTP 29.0.5 erts_internal:cmp_term oracle"
    );
}

// ---------------------------------------------------------------------------
// Cross-type rank boundaries (pairwise)
// ---------------------------------------------------------------------------

/// Each adjacent rank boundary: lower-rank term < higher-rank term.
///
/// Oracle: the canonical order above; every pair here is two adjacent ranks.
#[test]
fn cross_type_rank_boundaries() {
    let cases: Vec<(Term, Term, &str)> = vec![
        (Term::int(99), atom("a"), "number < atom"),
        (atom("z"), reference("nonode@nohost", 0, &[1]), "atom < ref"),
        (
            reference("nonode@nohost", 0, &[1]),
            port("nonode@nohost", 0, 0),
            "ref < port",
        ),
        (
            port("nonode@nohost", 0, 0),
            pid("nonode@nohost", 1, 0, 0),
            "port < pid",
        ),
        (
            pid("nonode@nohost", 1, 0, 0),
            Term::tuple(vec![]),
            "pid < tuple",
        ),
        (
            Term::tuple(vec![Term::int(1)]),
            Term::map_from_pairs(vec![(atom("a"), Term::int(1))]),
            "tuple < map",
        ),
        (
            Term::map_from_pairs(vec![(atom("a"), Term::int(1))]),
            Term::nil(),
            "map < nil",
        ),
        (
            Term::nil(),
            Term::cons(Term::int(1), Term::nil()),
            "nil < list",
        ),
        (
            Term::cons(Term::int(1), Term::nil()),
            Term::binary(vec![1]),
            "list < bitstring",
        ),
    ];

    for (lo, hi, label) in cases {
        assert_eq!(lo.cmp(&hi), Ordering::Less, "{label}: lo < hi");
        assert_eq!(
            hi.cmp(&lo),
            Ordering::Greater,
            "{label}: hi > lo (antisymmetry)"
        );
    }
}

// ---------------------------------------------------------------------------
// Numeric cross-type subtleties
// ---------------------------------------------------------------------------

/// Integer vs float: the two orders disagree, so each is asserted separately.
///
/// The ARITHMETIC order (`cmp_arith`, the `<`/`>` operators) interleaves them
/// by numeric value. The EXACT order (`Ord::cmp`, `erts_internal:cmp_term`)
/// sorts every integer before every float and never inspects the values.
///
/// `==` is true across the type on numeric equality; `=:=` is always false.
///
/// Oracle (erl 29.0.5):
///   1 == 1.0  -> true     1 =:= 1.0 -> false
///   1 <  1.5  -> true     2 >  1.5  -> true      -5 < -4.0 -> true
///   erts_internal:cmp_term(1, 1.5)     -> -1
///   erts_internal:cmp_term(2, 1.5)     -> -1
///   erts_internal:cmp_term(-5, -4.0)   -> -1
///   erts_internal:cmp_term(1.5, 2)     -> 1
#[test]
fn int_vs_float_value_ordering() {
    // 1 vs 1.0: numerically equal under `==`, still ordered under the exact
    // order (which is what keeps `Ord` total).
    assert_eq!(Term::int(1).cmp(&Term::float(1.0)), Ordering::Less);
    assert_eq!(Term::float(1.0).cmp(&Term::int(1)), Ordering::Greater);
    assert!(Term::int(1).cmp_equiv_eq(&Term::float(1.0)), "1 == 1.0");
    assert!(Term::int(1) != Term::float(1.0), "1 =:= 1.0 is false");

    // Arithmetic order: by value.
    assert_eq!(Term::int(1).cmp_arith(&Term::float(1.5)), Ordering::Less);
    assert_eq!(Term::int(2).cmp_arith(&Term::float(1.5)), Ordering::Greater);
    assert_eq!(Term::int(-5).cmp_arith(&Term::float(-4.0)), Ordering::Less);

    // Exact order: by type, so 2 precedes 1.5 where the arithmetic order does
    // the opposite.
    assert_eq!(Term::int(1).cmp(&Term::float(1.5)), Ordering::Less);
    assert_eq!(Term::int(2).cmp(&Term::float(1.5)), Ordering::Less);
    assert_eq!(Term::int(-5).cmp(&Term::float(-4.0)), Ordering::Less);
    assert_eq!(Term::float(1.5).cmp(&Term::int(2)), Ordering::Greater);
}

/// Bignum vs float compared arithmetically with NO precision loss, and the
/// separate exact order that ignores the values entirely.
///
/// `(1 bsl 64) + 1` vs `float(1 bsl 64)`: the float is exactly `2^64`; the
/// integer is strictly larger, so ARITHMETICALLY the integer sorts after the
/// float despite both casting to the same `f64`. That lossless comparison is
/// the property worth pinning, and it lives in `cmp_arith` -- the exact order
/// short-circuits to the type rank before it ever compares magnitudes.
///
/// Oracle (erl 29.0.5):
///   Big = (1 bsl 64)+1, F = float(1 bsl 64)
///   Big < F -> false, Big > F -> true, Big == F -> false
///   (1 bsl 64) == F -> true; lists:sort([F, (1 bsl 64)]) keeps [F, int]
///   erts_internal:cmp_term((1 bsl 64)+1, F) -> -1   (integer first, by TYPE)
///   erts_internal:cmp_term(-(1 bsl 64)-1, float(-(1 bsl 64))) -> -1
#[test]
fn bignum_vs_float_exact_ordering() {
    // 2^60 + 1 stays a bignum only above i64::MAX; use 2^64 + 1 to be safe and
    // pair it with the float 2^64, which is exactly representable.
    let two_64_plus_1 = bigint("18446744073709551617"); // 2^64 + 1
    let f_two_64 = Term::float(18446744073709551616.0); // exactly 2^64

    assert_eq!(
        two_64_plus_1.cmp_arith(&f_two_64),
        Ordering::Greater,
        "2^64+1 > float(2^64) arithmetically: the +1 makes the integer strictly larger"
    );
    assert!(
        !two_64_plus_1.cmp_equiv_eq(&f_two_64),
        "2^64+1 /= float(2^64) under =="
    );
    assert_eq!(
        two_64_plus_1.cmp(&f_two_64),
        Ordering::Less,
        "exact order puts the bignum first regardless of magnitude"
    );

    // The exactly-representable bignum compares EQUAL to its float under `==`.
    let two_64 = bigint("18446744073709551616"); // 2^64
    assert!(
        two_64.cmp_equiv_eq(&f_two_64),
        "2^64 == float(2^64): exactly representable"
    );
    assert_eq!(
        two_64.cmp(&f_two_64),
        Ordering::Less,
        "2^64 (int) sorts before float(2^64) in the exact order"
    );

    // Negative side: -(2^64) - 1 is arithmetically smaller, and is also first
    // in the exact order -- here the two orders happen to agree.
    let neg = bigint("-18446744073709551617");
    let f_neg = Term::float(-18446744073709551616.0);
    assert_eq!(
        neg.cmp_arith(&f_neg),
        Ordering::Less,
        "-(2^64)-1 < float(-(2^64)) arithmetically"
    );
    assert_eq!(neg.cmp(&f_neg), Ordering::Less);
}

/// Exact float ordering uses OTP's sortable-bit transform, which distinguishes
/// signed zero as `-0.0 < +0.0` even though arithmetic `<` is false both ways.
///
/// Pinned OTP 29.0.5:
/// `erts_internal:cmp_term(-0.0, 0.0) -> -1` and the reverse -> `1`.
#[test]
fn exact_signed_zero_order_matches_otp() {
    let negative = Term::float(-0.0);
    let positive = Term::float(0.0);
    assert_ne!(negative, positive, "signed zeros are not =:=");
    assert_eq!(negative.cmp(&positive), Ordering::Less);
    assert_eq!(positive.cmp(&negative), Ordering::Greater);
    assert!(negative.cmp_equiv_eq(&positive), "signed zeros are ==");
}

/// PID and port node creation is part of exact identity after the ordinary
/// numeric fields and node sysname have tied.
///
/// Pinned OTP 29.0.5, using hand-crafted `NEW_PID_EXT` / `NEW_PORT_EXT` terms
/// with node `a@b`, id 7, and creation 1 vs 2: both pairs are `=:= false`,
/// `erts_internal:cmp_term(creation_1, creation_2) -> -1`, and occupy two map
/// entries.
#[test]
fn pid_and_port_creation_order_matches_otp() {
    let pid1 = pid("a@b", 7, 0, 1);
    let pid2 = pid("a@b", 7, 0, 2);
    assert_ne!(pid1, pid2);
    assert_eq!(pid1.cmp(&pid2), Ordering::Less);
    assert_eq!(pid2.cmp(&pid1), Ordering::Greater);

    let port1 = port("a@b", 7, 1);
    let port2 = port("a@b", 7, 2);
    assert_ne!(port1, port2);
    assert_eq!(port1.cmp(&port2), Ordering::Less);
    assert_eq!(port2.cmp(&port1), Ordering::Greater);

    let pid_map = Term::map_from_pairs(vec![(pid2, Term::int(2)), (pid1, Term::int(1))]);
    let port_map = Term::map_from_pairs(vec![(port2, Term::int(2)), (port1, Term::int(1))]);
    assert!(matches!(pid_map.view(), ReprView::Map(map) if map.len() == 2));
    assert!(matches!(port_map.view(), ReprView::Map(map) if map.len() == 2));
}

// ---------------------------------------------------------------------------
// Tuples and lists
// ---------------------------------------------------------------------------

/// Tuples: arity first, then elementwise.
///
/// Oracle (erl 29.0.5): {} < {1} < {1,2}; {1,2} < {1,3}; {2} > {1,9999}.
#[test]
fn tuple_arity_then_elementwise() {
    let t0 = Term::tuple(vec![]);
    let t1 = Term::tuple(vec![Term::int(1)]);
    let t2 = Term::tuple(vec![Term::int(1), Term::int(2)]);
    assert_eq!(t0.cmp(&t1), Ordering::Less, "{{}} < {{1}} (arity)");
    assert_eq!(t1.cmp(&t2), Ordering::Less, "{{1}} < {{1,2}} (arity)");

    let a = Term::tuple(vec![Term::int(1), Term::int(2)]);
    let b = Term::tuple(vec![Term::int(1), Term::int(3)]);
    assert_eq!(a.cmp(&b), Ordering::Less, "{{1,2}} < {{1,3}} (elementwise)");

    // Arity dominates element value: {2} (arity 1) < {1,9999} (arity 2).
    let lo = Term::tuple(vec![Term::int(2)]);
    let hi = Term::tuple(vec![Term::int(1), Term::int(9999)]);
    assert_eq!(lo.cmp(&hi), Ordering::Less, "arity beats element value");
}

/// Lists: elementwise, then the tail (including improper tails).
///
/// Oracle (erl 29.0.5):
///   [1,2] < [1,2,3]   (shorter proper list is a prefix)
///   [1|2] < [1,2,3]   (tail 2 is a number; rank 0 < list rank 9)
///   [1,2|3] vs [1,2|4] -> the improper tail decides: [1,2|3] < [1,2|4]
#[test]
fn list_elementwise_then_tail() {
    let proper_short = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
    let proper_long = Term::cons(
        Term::int(1),
        Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
    );
    assert_eq!(
        proper_short.cmp(&proper_long),
        Ordering::Less,
        "[1,2] < [1,2,3]"
    );

    // [1|2]: head 1, improper tail 2 (a number). [1,2,3]: head 1, tail is a
    // list. After head 1==1, tail 2 (rank 0) < tail [2,3] (rank 9).
    let improper = Term::cons(Term::int(1), Term::int(2));
    assert_eq!(
        improper.cmp(&proper_long),
        Ordering::Less,
        "[1|2] < [1,2,3]"
    );

    // Improper tail decides when the proper prefix is equal.
    let imp3 = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::int(3)));
    let imp4 = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::int(4)));
    assert_eq!(imp3.cmp(&imp4), Ordering::Less, "[1,2|3] < [1,2|4]");
}

// ---------------------------------------------------------------------------
// Maps: size first, then two-phase (all keys, then all values)
// ---------------------------------------------------------------------------

/// Maps order by size first, then keys-as-sorted-set, then values in key
/// order -- in TWO phases (all keys, then all values), not interleaved.
///
/// Oracle (erl 29.0.5):
///   #{} < #{a=>1}                              (size)
///   #{1=>0, 3=>0} > #{1=>9, 2=>0}              (keys phase: 3 > 2 decides)
///   #{1=>5, 2=>0} > #{1=>0, 2=>9}              (values phase: first value 5>0)
#[test]
fn map_size_then_two_phase_key_value() {
    let empty = Term::map_from_pairs(vec![]);
    let one = Term::map_from_pairs(vec![(atom("a"), Term::int(1))]);
    assert_eq!(empty.cmp(&one), Ordering::Less, "#{{}} < #{{a=>1}} (size)");

    // Keys phase decides before values: key 3 > 2 wins even though the first
    // value (0) is less than the other map's first value (9).
    let a = Term::map_from_pairs(vec![
        (Term::int(1), Term::int(0)),
        (Term::int(3), Term::int(0)),
    ]);
    let b = Term::map_from_pairs(vec![
        (Term::int(1), Term::int(9)),
        (Term::int(2), Term::int(0)),
    ]);
    assert_eq!(
        a.cmp(&b),
        Ordering::Greater,
        "#{{1=>0,3=>0}} > #{{1=>9,2=>0}}: keys phase (3>2) beats values phase"
    );

    // Values phase: keys identical, first differing value decides.
    let c = Term::map_from_pairs(vec![
        (Term::int(1), Term::int(5)),
        (Term::int(2), Term::int(0)),
    ]);
    let d = Term::map_from_pairs(vec![
        (Term::int(1), Term::int(0)),
        (Term::int(2), Term::int(9)),
    ]);
    assert_eq!(
        c.cmp(&d),
        Ordering::Greater,
        "#{{1=>5,2=>0}} > #{{1=>0,2=>9}}: keys equal, first value 5>0 decides"
    );
}

/// Map atom keys use atom term order, not the registry index used by OTP's
/// private flat-map layout.
///
/// The names are interned in reverse lexical order so the two orders disagree.
/// The pinned OTP 29.0.5 oracle reports:
///
/// ```text
/// erts_internal:cmp_term(#{zzz_persistent_map_probe => 1},
///                         #{aaa_persistent_map_probe => 1}) = 1
/// ```
///
/// OTP source: `erts/emulator/beam/erl_utils.h` limits
/// `erts_cmp_flatmap_keys` to internal storage order, while
/// `erts/emulator/beam/utils.c::compare_flatmap_atom_keys` recovers lexical
/// atom order for observable map comparison.
#[test]
fn map_atom_keys_use_lexical_order_when_registry_order_differs() {
    let zed = atom("zzz_term_ordering_differential_atom_key");
    let ann = atom("aaa_term_ordering_differential_atom_key");

    let ReprView::Atom(zed_atom) = zed.view() else {
        unreachable!("atom helper constructs an atom")
    };
    let ReprView::Atom(ann_atom) = ann.view() else {
        unreachable!("atom helper constructs an atom")
    };
    assert!(
        zed_atom.index() < ann_atom.index(),
        "reverse interning must make registry and lexical order disagree"
    );
    assert_eq!(zed.cmp(&ann), Ordering::Greater, "atoms order lexically");

    let small_zed = Term::map_from_pairs(vec![(zed.clone(), Term::int(1))]);
    let small_ann = Term::map_from_pairs(vec![(ann.clone(), Term::int(1))]);
    assert_eq!(
        small_zed.cmp(&small_ann),
        Ordering::Greater,
        "flat maps must compare atom keys in lexical term order"
    );

    let common: Vec<_> = (0..32)
        .map(|key| (Term::int(key), Term::int(key)))
        .collect();
    let mut zed_pairs = common.clone();
    zed_pairs.push((zed, Term::int(1)));
    let mut ann_pairs = common;
    ann_pairs.push((ann, Term::int(1)));
    let large_zed = Term::map_from_pairs(zed_pairs);
    let large_ann = Term::map_from_pairs(ann_pairs);
    assert!(matches!(large_zed.view(), ReprView::HamtMap(_)));
    assert!(matches!(large_ann.view(), ReprView::HamtMap(_)));
    assert_eq!(
        large_zed.cmp(&large_ann),
        Ordering::Greater,
        "HAMTs must compare atom keys in lexical term order"
    );
}

// ---------------------------------------------------------------------------
// Bitstrings: bits MSB-first, then bit length
// ---------------------------------------------------------------------------

/// Bitstrings compare by significant bits MSB-first up to the shorter length,
/// then by bit length.
///
/// Oracle (erl 29.0.5):
///   <<>> < <<1,2,3>> < <<1:3>>
///   (<<1,2,3>> first byte = 00000001; <<1:3>> = 001; the 3rd bit differs:
///    0 vs 1, so <<1,2,3>> < <<1:3>>)
#[test]
fn bitstring_bits_then_length() {
    let empty = Term::binary(vec![]);
    let three_bytes = Term::binary(vec![1, 2, 3]);
    let three_bits = int_bits(1, 3); // <<1:3>> = bits 001

    assert_eq!(empty.cmp(&three_bytes), Ordering::Less, "<<>> < <<1,2,3>>");
    assert_eq!(
        three_bytes.cmp(&three_bits),
        Ordering::Less,
        "<<1,2,3>> < <<1:3>>: 3rd significant bit 0 < 1"
    );

    // Pure length tiebreak: the shorter bitstring is a PREFIX of the longer,
    // so all shared bits are equal and the shorter one is less.
    // <<2:3>> = 010, <<4:4>> = 0100; 010 is a prefix of 0100.
    // Oracle (erl 29.0.5): <<2:3>> < <<4:4>> -> true.
    let three = int_bits(2, 3); // <<2:3>> = 010
    let four = int_bits(4, 4); // <<4:4>> = 0100
    assert_eq!(
        three.cmp(&four),
        Ordering::Less,
        "<<2:3>> < <<4:4>> (length)"
    );
}

// ---------------------------------------------------------------------------
// Equality operators (==, =:=) cross-type
// ---------------------------------------------------------------------------

/// `==` (arithmetic equality) vs `=:=` (exact equality) on numerics.
///
/// Oracle (erl 29.0.5):
///   1 == 1.0  -> true     1 =:= 1.0 -> false
///   1 == 1    -> true     1.0 =:= 1.0 -> true
#[test]
fn equality_operators_numeric() {
    // cmp_equiv_eq is the `==` (arithmetic) predicate; PartialEq is `=:=`.
    assert!(Term::int(1).cmp_equiv_eq(&Term::float(1.0)), "1 == 1.0");
    assert!(Term::int(1) != Term::float(1.0), "1 =:= 1.0 false");

    assert!(Term::int(1).cmp_equiv_eq(&Term::int(1)), "1 == 1");
    assert!(Term::int(1) == Term::int(1), "1 =:= 1");
    assert!(Term::float(1.0) == Term::float(1.0), "1.0 =:= 1.0");

    // +0.0 =:= -0.0 is false (bit-exact), but == is true.
    assert!(
        Term::float(0.0) != Term::float(-0.0),
        "+0.0 =:= -0.0 is false (=:= is bit-exact)"
    );
    assert!(
        Term::float(0.0).cmp_equiv_eq(&Term::float(-0.0)),
        "+0.0 == -0.0 is true (numeric)"
    );
}

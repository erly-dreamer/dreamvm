//! Differential oracle for BEAM map term ordering, pinned to OTP 29.0.5.
//!
//! # The rule
//!
//! Two maps are ordered by **size**, then by their **key sets in ascending
//! term order**, then by their **values in ascending key order**. Keys are
//! always compared in the EXACT order (a numerically-equal integer sorts
//! before the float); values inherit the caller's arithmetic/exact mode.
//!
//! # Where the rule comes from
//!
//! `erts/emulator/beam/utils.c`, `erts_cmp_compound`, the
//! `_TAG_HEADER_MAP` arm. A flat map stores its keys in term order *except*
//! that the atom run is stored sorted by atom-table index. That storage
//! detail never reaches the verdict:
//!
//! * `compare_flatmap_atom_keys` walks the two index-sorted atom runs in
//!   parallel and then picks the **smallest atom of the symmetric difference
//!   by `erts_cmp_atoms`** -- byte-wise atom *name* order
//!   (`erl_utils.h:193`). The map owning that atom is the lesser map. For two
//!   equal-size maps that is exactly "compare the term-order-sorted key
//!   sequences lexicographically": every key below the smallest differing one
//!   is common to both, so it occupies the same prefix position in both.
//! * `FLATMAP_ATOM_VALUES` compares the values of shared atom keys and keeps
//!   the verdict belonging to the **smallest key by `erts_cmp_atoms`**, again
//!   name order, not index order.
//! * The number and "rest" partitions are stored and compared in plain term
//!   order, and the three partitions are pushed keys-first, values-second,
//!   so all keys are compared before any value.
//! * The hash-map arm (>32 entries) iterates in hash order but resolves both
//!   the key verdict and the value verdict through the same "smallest
//!   differing key in term order" tie-break, so large maps obey the identical
//!   rule.
//!
//! An atom-table index is a per-VM intern artifact and is not reproducible
//! across implementations, so a comparison that consulted it could not be
//! BEAM-compatible even in principle.
//!
//! # One deliberate deviation: OTP's exact-mode shortcut
//!
//! Everything above describes `erts_cmp_compound`'s arithmetic path
//! (`exact == 0`) -- what `<`, `=<`, `>`, `>=`, `lists:sort/1`, `ordsets`,
//! `gb_trees`, `gb_sets`, and ETS `ordered_set` use. In the *exact* mode
//! (`exact == 1`, reached from `erts_internal:cmp_term/2`) OTP short-circuits
//! flat maps to a plain term-array compare -- "We only care about equality so
//! we can compare the maps as two term arrays" -- which compares the stored
//! key tuple and the stored value array positionally and therefore returns a
//! sign that depends on the VM's atom-table order. On the same pair OTP's
//! `cmp_term/2` can disagree with OTP's own `<`.
//!
//! DREAM uses one map walk for both modes, so `Term: Ord` (exact) and
//! `Term::cmp_arith` differ only in their numeric tie-breaks and both agree
//! with OTP's `<`. The cases below are pinned from the operators for that
//! reason. See `docs/process/upstream-footguns.md`, "Map term ordering".
//!
//! # Provenance
//!
//! Every expectation below was produced by
//! `crates/dreamvm-test-fixtures/sources/map_term_order_diff.erl` under the
//! `mise.toml`-pinned OTP 29.0.5 (`erl -noshell -eval
//! 'map_term_order_diff:run()'`). The probe names in the comments match that
//! module's labels. If a case here fails, DREAM's map order has diverged from
//! C BEAM -- fix the comparator, never the expectation (ADR 0008).

use std::cmp::Ordering;

use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    Term::atom(name.parse::<erly_symbols::Atom>().expect("valid atom"))
}

fn map(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_pairs(pairs)
}

fn list(elements: Vec<Term>) -> Term {
    elements
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// The exact term order -- what `Term: Ord` implements.
///
/// For maps it agrees with the arithmetic order the operators use except on
/// numerically-equal integer/float leaves, which the numeric cases below pin
/// separately.
fn cmp(a: &Term, b: &Term) -> Ordering {
    a.cmp(b)
}

/// Intern an atom and report the registry index the old comparator used.
fn atom_and_index(name: &str) -> (Term, u32) {
    let term = atom(name);
    let index = match term.view() {
        ReprView::Atom(packed) => packed.index(),
        _ => unreachable!("Term::atom produces an atom view"),
    };
    (term, index)
}

// ---------------------------------------------------------------------------
// The six probes from the defect report
// ---------------------------------------------------------------------------

/// OTP 29.0.5: `p1_a9_lt_b1 = true`, `p2_value_by_key_order = lt`,
/// `p5_z_lt_ab = true`, `p6_a1_lt_a2 = true`, and `lists:sort/1` /
/// `ordsets:from_list/1` both put `#{a => 9}` first.
#[test]
fn defect_report_probes_match_otp() {
    let a9 = map(vec![(atom("a"), Term::int(9))]);
    let b1 = map(vec![(atom("b"), Term::int(1))]);
    assert_eq!(cmp(&a9, &b1), Ordering::Less, "p1: #{{a=>9}} < #{{b=>1}}");

    let ab_left = map(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(9))]);
    let ab_right = map(vec![(atom("a"), Term::int(2)), (atom("b"), Term::int(1))]);
    assert_eq!(
        cmp(&ab_left, &ab_right),
        Ordering::Less,
        "p2: #{{a=>1,b=>9}} < #{{a=>2,b=>1}} -- the smallest key 'a' decides \
         the value phase"
    );

    let mut sorted = vec![b1.clone(), a9.clone()];
    sorted.sort();
    assert_eq!(sorted, vec![a9.clone(), b1.clone()], "p3/p4: sort order");

    let z1 = map(vec![(atom("z"), Term::int(1))]);
    let ab = map(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))]);
    assert_eq!(cmp(&z1, &ab), Ordering::Less, "p5: size decides first");

    let a1 = map(vec![(atom("a"), Term::int(1))]);
    let a2 = map(vec![(atom("a"), Term::int(2))]);
    assert_eq!(
        cmp(&a1, &a2),
        Ordering::Less,
        "p6: equal keys, value decides"
    );
}

// ---------------------------------------------------------------------------
// Atom keys follow name order, never the intern index
// ---------------------------------------------------------------------------

/// The regression this file exists for.
///
/// DREAM interns atoms in first-use order, so interning a name-late atom
/// first makes registry-index order and name order disagree. OTP's verdict is
/// `erts_cmp_atoms`, i.e. the name; the index is an internal storage detail
/// of C BEAM's flat map and is not observable term order.
///
/// OTP 29.0.5 (`a1_singles_sorted`): sorting one singleton map per atom
/// produced strict name order `aa_mtod < bb_mtod < ... < zz_mtod` even though
/// the module's literal pool lists them in reverse.
#[test]
fn atom_keys_compare_by_name_not_intern_index() {
    // Intern name-late first so it takes the lower registry index.
    let (zed, zed_index) = atom_and_index("zzz_mapkeyorder_uniq");
    let (ann, ann_index) = atom_and_index("aaa_mapkeyorder_uniq");
    assert!(
        zed_index < ann_index,
        "first-interned name takes the lower registry index; without that the \
         case cannot discriminate name order from index order"
    );
    assert!(ann < zed, "sanity: bare atom term order is aaa < zzz");

    let map_zed = map(vec![(zed, Term::int(1))]);
    let map_ann = map(vec![(ann, Term::int(1))]);
    assert_eq!(
        cmp(&map_ann, &map_zed),
        Ordering::Less,
        "map atom-key order is the atom NAME order, not the registry index"
    );
}

/// Same discrimination with a shared key present, so the atom run has two
/// entries and the differing key is not at position 0 of the run in index
/// order. OTP `a2_pairs_sorted` puts the pair maps in name order of their
/// distinct key.
#[test]
fn atom_key_name_order_survives_a_shared_key() {
    let (zed, zed_index) = atom_and_index("zzz_mapshared_uniq");
    let (ann, ann_index) = atom_and_index("aaa_mapshared_uniq");
    let (shared, shared_index) = atom_and_index("mmm_mapshared_uniq");
    assert!(
        zed_index < ann_index && ann_index < shared_index,
        "intern order fixes the indices: zzz < aaa < mmm"
    );

    let with_zed = map(vec![(zed, Term::int(1)), (shared.clone(), Term::int(0))]);
    let with_ann = map(vec![(ann, Term::int(1)), (shared, Term::int(0))]);
    assert_eq!(
        cmp(&with_ann, &with_zed),
        Ordering::Less,
        "the distinct atom key decides by name, not by index"
    );
}

/// OTP `a4_value_by_key_order = lt`, `a5_value_later_key = gt`: with equal key
/// sets, the value under the name-smallest key decides, and a later key only
/// matters when the earlier ones tie.
#[test]
fn value_phase_walks_keys_in_name_order() {
    let (zed, zed_index) = atom_and_index("zzz_mapvalorder_uniq");
    let (ann, ann_index) = atom_and_index("aaa_mapvalorder_uniq");
    assert!(
        zed_index < ann_index,
        "index order disagrees with name order"
    );

    let left = map(vec![
        (ann.clone(), Term::int(1)),
        (zed.clone(), Term::int(9)),
    ]);
    let right = map(vec![
        (ann.clone(), Term::int(2)),
        (zed.clone(), Term::int(0)),
    ]);
    assert_eq!(
        cmp(&left, &right),
        Ordering::Less,
        "a4: value 1 < 2 under the name-smallest key 'aaa' wins over 9 > 0 \
         under 'zzz'"
    );

    let tie = map(vec![(ann, Term::int(1)), (zed, Term::int(0))]);
    assert_eq!(
        cmp(&left, &tie),
        Ordering::Greater,
        "a5: 'aaa' ties, so 'zzz' decides"
    );
}

// ---------------------------------------------------------------------------
// Equal size, different keys -- OTP probes e1..e14
// ---------------------------------------------------------------------------

#[test]
fn equal_size_different_keys_match_otp() {
    let m = |pairs: Vec<(&str, i64)>| {
        map(pairs
            .into_iter()
            .map(|(k, v)| (atom(k), Term::int(v)))
            .collect())
    };

    // (left, right, expected, probe label)
    let cases: Vec<(Term, Term, Ordering, &str)> = vec![
        (m(vec![("a", 1)]), m(vec![("b", 1)]), Ordering::Less, "e1"),
        (
            m(vec![("b", 1)]),
            m(vec![("a", 1)]),
            Ordering::Greater,
            "e2",
        ),
        (
            m(vec![("a", 1), ("c", 1)]),
            m(vec![("a", 1), ("b", 1)]),
            Ordering::Greater,
            "e3",
        ),
        (
            m(vec![("a", 1), ("b", 1)]),
            m(vec![("a", 1), ("c", 1)]),
            Ordering::Less,
            "e4",
        ),
        // The smallest key of the symmetric difference decides even when the
        // larger keys point the other way: {a,z} vs {b,c} -> 'a' is unique to
        // the left, so the left map is lesser.
        (
            m(vec![("a", 1), ("z", 1)]),
            m(vec![("b", 1), ("c", 1)]),
            Ordering::Less,
            "e5",
        ),
        (
            m(vec![("b", 1), ("c", 1)]),
            m(vec![("a", 1), ("z", 1)]),
            Ordering::Greater,
            "e6",
        ),
        // Any key difference outranks every value difference.
        (
            m(vec![("a", 999), ("c", 0)]),
            m(vec![("a", 0), ("b", 999)]),
            Ordering::Greater,
            "e7",
        ),
        (
            m(vec![("a", 1), ("b", 9)]),
            m(vec![("a", 2), ("b", 1)]),
            Ordering::Less,
            "e8",
        ),
        (
            m(vec![("a", 1), ("b", 1)]),
            m(vec![("a", 1), ("b", 2)]),
            Ordering::Less,
            "e9",
        ),
        (
            m(vec![("a", 1), ("b", 1), ("c", 9)]),
            m(vec![("a", 1), ("b", 2), ("c", 0)]),
            Ordering::Less,
            "e10",
        ),
        (
            m(vec![("a", 1), ("b", 1)]),
            m(vec![("a", 1), ("b", 1)]),
            Ordering::Equal,
            "e11",
        ),
        (map(vec![]), map(vec![]), Ordering::Equal, "e12"),
        (map(vec![]), m(vec![("a", 1)]), Ordering::Less, "e13"),
        (
            m(vec![("a", 1)]),
            m(vec![("a", 1), ("b", 2)]),
            Ordering::Less,
            "e14",
        ),
    ];

    for (left, right, expected, label) in cases {
        assert_eq!(cmp(&left, &right), expected, "{label}");
        assert_eq!(
            cmp(&right, &left),
            expected.reverse(),
            "{label}: antisymmetry"
        );
    }
}

// ---------------------------------------------------------------------------
// Mixed-type keys and the cross-type rank ladder -- OTP probes m1..m5
// ---------------------------------------------------------------------------

/// One key per rank. OTP `m4_rank_ladder` is a strictly increasing ladder:
/// number < atom < tuple < map < nil < list < bitstring.
fn rank_keys() -> Vec<Term> {
    vec![
        Term::int(7),
        atom("foo_mtod"),
        Term::tuple(vec![atom("tup")]),
        map(vec![(atom("k"), atom("v"))]),
        Term::nil(),
        list(vec![Term::int(1)]),
        Term::binary(b"b".to_vec()),
    ]
}

#[test]
fn singleton_maps_follow_the_key_rank_ladder() {
    let keys = rank_keys();
    for (i, left_key) in keys.iter().enumerate() {
        for (j, right_key) in keys.iter().enumerate() {
            let left = map(vec![(left_key.clone(), Term::int(0))]);
            let right = map(vec![(right_key.clone(), Term::int(0))]);
            assert_eq!(
                cmp(&left, &right),
                i.cmp(&j),
                "m4: rank ladder position {i} vs {j}"
            );
        }
    }
}

#[test]
fn mixed_type_keys_match_otp() {
    // #{1 => a, atom_mtod => b, <<"bin">> => c, {t} => d, [l] => e}
    let base = |last: Term, first: Term| {
        map(vec![
            (first, atom("a")),
            (atom("atom_mtod"), atom("b")),
            (Term::binary(b"bin".to_vec()), atom("c")),
            (Term::tuple(vec![atom("t")]), atom("d")),
            (last, atom("e")),
        ])
    };
    let m1 = base(list(vec![atom("l")]), Term::int(1));
    let m2 = base(list(vec![atom("z")]), Term::int(1));
    let m3 = base(list(vec![atom("l")]), Term::int(2));

    assert_eq!(cmp(&m1, &m2), Ordering::Less, "m2: the list key decides");
    assert_eq!(cmp(&m1, &m3), Ordering::Less, "m3: the number key decides");
}

// ---------------------------------------------------------------------------
// Integer / float keys -- OTP probes n1..n8
// ---------------------------------------------------------------------------

#[test]
fn numeric_keys_use_the_exact_order() {
    let int_key = map(vec![(Term::int(1), atom("a"))]);
    let float_key = map(vec![(Term::float(1.0), atom("a"))]);
    assert_eq!(
        cmp(&int_key, &float_key),
        Ordering::Less,
        "n1: map keys are compared in the EXACT order, integer before float"
    );

    let both = map(vec![
        (Term::int(1), atom("a")),
        (Term::float(1.0), atom("b")),
    ]);
    let ReprView::Map(pairs) = both.view() else {
        unreachable!("a two-entry map is a flat map")
    };
    assert_eq!(pairs.len(), 2, "n3: 1 and 1.0 are distinct keys");
    assert!(
        matches!(pairs.as_slice()[0].0.view(), ReprView::Int(_)),
        "n4: the integer key sorts first"
    );

    // n6: with equal keys the value phase inherits the caller's mode. In the
    // exact order the integer value still sorts first.
    let int_value = map(vec![(atom("k"), Term::int(1))]);
    let float_value = map(vec![(atom("k"), Term::float(1.0))]);
    assert_eq!(cmp(&int_value, &float_value), Ordering::Less, "n6");
    // n5: `<` is the arithmetic order, where 1 and 1.0 tie.
    assert_eq!(
        int_value.cmp_arith(&float_value),
        Ordering::Equal,
        "n5: `#{{k=>1}} < #{{k=>1.0}}` is false in OTP"
    );

    assert_eq!(
        cmp(
            &map(vec![(Term::float(1.5), atom("a"))]),
            &map(vec![(Term::float(2.5), atom("a"))])
        ),
        Ordering::Less,
        "n7"
    );
    assert_eq!(
        cmp(
            &map(vec![(Term::float(-0.0), atom("a"))]),
            &map(vec![(Term::float(0.0), atom("a"))])
        ),
        Ordering::Less,
        "n8: -0.0 sorts before 0.0 in the exact key order"
    );
}

// ---------------------------------------------------------------------------
// Nesting and maps as keys -- OTP probes d1..d6, k1..k5
// ---------------------------------------------------------------------------

#[test]
fn nested_maps_match_otp() {
    let nest = |inner: Term| map(vec![(atom("a"), inner)]);
    let x1 = map(vec![(atom("x"), Term::int(1))]);
    let y1 = map(vec![(atom("y"), Term::int(1))]);
    let x2 = map(vec![(atom("x"), Term::int(2))]);

    assert_eq!(cmp(&nest(x1.clone()), &nest(y1)), Ordering::Less, "d1");
    assert_eq!(cmp(&nest(x1.clone()), &nest(x2)), Ordering::Less, "d2");

    let deep = |leaf: &str| {
        nest(map(vec![(
            atom("x"),
            map(vec![(atom(leaf), Term::int(1))]),
        )]))
    };
    assert_eq!(cmp(&deep("p"), &deep("q")), Ordering::Less, "d3");

    // A nested map reached through a list and through a tuple.
    let y0 = map(vec![(atom("y"), Term::int(0))]);
    assert_eq!(
        cmp(&nest(list(vec![x1.clone()])), &nest(list(vec![y0.clone()]))),
        Ordering::Less,
        "d4"
    );
    assert_eq!(
        cmp(
            &nest(Term::tuple(vec![x1.clone()])),
            &nest(Term::tuple(vec![y0]))
        ),
        Ordering::Less,
        "d5"
    );
}

#[test]
fn maps_as_map_keys_match_otp() {
    let key = |name: &str, value: i64| map(vec![(atom(name), Term::int(value))]);
    let outer = |k: Term, v: Term| map(vec![(k, v)]);
    let v = atom("v");

    assert_eq!(
        cmp(
            &outer(key("x", 1), v.clone()),
            &outer(key("y", 1), v.clone())
        ),
        Ordering::Less,
        "k1: the inner key set decides"
    );
    assert_eq!(
        cmp(
            &outer(key("x", 1), v.clone()),
            &outer(key("x", 2), v.clone())
        ),
        Ordering::Less,
        "k2: the inner value decides"
    );
    assert_eq!(
        cmp(
            &outer(key("x", 1), Term::int(1)),
            &outer(key("x", 1), Term::int(2))
        ),
        Ordering::Less,
        "k3: identical map keys, outer values decide"
    );
    let two = map(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))]);
    assert_eq!(
        cmp(&outer(two, v.clone()), &outer(key("a", 1), v)),
        Ordering::Greater,
        "k4: the larger map key sorts later"
    );
}

// ---------------------------------------------------------------------------
// Sorting a shuffled corpus -- OTP probe s1_sorted
// ---------------------------------------------------------------------------

/// The same corpus `map_term_order_diff:corpus/0` builds, in source order.
fn corpus() -> Vec<Term> {
    vec![
        map(vec![(atom("b"), Term::int(1))]),
        map(vec![(atom("a"), Term::int(9))]),
        map(vec![(atom("z"), Term::int(1))]),
        map(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))]),
        map(vec![(atom("a"), Term::int(1))]),
        map(vec![(atom("a"), Term::int(2))]),
        map(vec![]),
        map(vec![(atom("a"), Term::int(1)), (atom("c"), Term::int(0))]),
        map(vec![(atom("b"), Term::int(0)), (atom("c"), Term::int(0))]),
        map(vec![(Term::int(1), atom("x"))]),
        map(vec![(atom("atom_mtod"), atom("x"))]),
        map(vec![(Term::binary(b"k".to_vec()), atom("x"))]),
        map(vec![
            (atom("aa_mtod"), Term::int(1)),
            (atom("zz_mtod"), Term::int(9)),
        ]),
        map(vec![
            (atom("aa_mtod"), Term::int(2)),
            (atom("zz_mtod"), Term::int(0)),
        ]),
        map(vec![(atom("a"), map(vec![(atom("x"), Term::int(1))]))]),
        map(vec![(atom("a"), map(vec![(atom("y"), Term::int(0))]))]),
    ]
}

/// OTP `s1_sorted`, as `(sorted keys, values in that key order)` signatures:
///
/// ```text
/// [{[],[]},{[1],[x]},{[a],[1]},{[a],[2]},{[a],[9]},{[a],[#{x => 1}]},
///  {[a],[#{y => 0}]},{[atom_mtod],[x]},{[b],[1]},{[z],[1]},{[<<107>>],[x]},
///  {[a,b],[1,2]},{[a,c],[1,0]},{[aa_mtod,zz_mtod],[1,9]},
///  {[aa_mtod,zz_mtod],[2,0]},{[b,c],[0,0]}]
/// ```
fn otp_sorted_corpus() -> Vec<Term> {
    let c = corpus();
    // Indices into `corpus()` in the order OTP's lists:sort/1 emitted them.
    [6, 9, 4, 5, 1, 14, 15, 10, 0, 2, 11, 3, 7, 12, 13, 8]
        .into_iter()
        .map(|i| c[i].clone())
        .collect()
}

#[test]
fn sorting_a_shuffled_corpus_matches_otp() {
    let expected = otp_sorted_corpus();

    // Every rotation of the input must land on the same order.
    let base = corpus();
    for rotation in 0..base.len() {
        let mut shuffled: Vec<Term> = base[rotation..]
            .iter()
            .chain(base[..rotation].iter())
            .cloned()
            .collect();
        shuffled.sort();
        assert_eq!(
            shuffled, expected,
            "rotation {rotation} must sort to the OTP order"
        );
    }

    let mut reversed: Vec<Term> = base.iter().rev().cloned().collect();
    reversed.sort();
    assert_eq!(reversed, expected, "s3: reversed input sorts identically");

    assert_eq!(
        expected.first(),
        Some(&map(vec![])),
        "s5: the empty map is the minimum"
    );
    assert_eq!(
        expected.last(),
        Some(&map(vec![
            (atom("b"), Term::int(0)),
            (atom("c"), Term::int(0))
        ])),
        "s4: #{{b=>0,c=>0}} is the maximum"
    );
}

// ---------------------------------------------------------------------------
// Large maps take the hash-array representation -- OTP probes l1..l9
// ---------------------------------------------------------------------------

fn big(extra: Vec<(Term, Term)>) -> Term {
    let mut pairs: Vec<(Term, Term)> = (1..=40).map(|n| (Term::int(n), Term::int(n))).collect();
    pairs.extend(extra);
    map(pairs)
}

#[test]
fn large_maps_match_otp() {
    let a = big(vec![(atom("extra_a_mtod"), Term::int(1))]);
    let b = big(vec![(atom("extra_b_mtod"), Term::int(1))]);
    let c = big(vec![(atom("extra_a_mtod"), Term::int(2))]);

    assert!(
        matches!(a.view(), ReprView::HamtMap(_)),
        "41 entries must take the hash-array representation"
    );
    assert_eq!(cmp(&a, &b), Ordering::Less, "l2: the extra key decides");
    assert_eq!(cmp(&a, &c), Ordering::Less, "l3: the extra value decides");
    assert_eq!(cmp(&a, &a), Ordering::Equal, "l4");
    assert_eq!(cmp(&big(vec![]), &a), Ordering::Less, "l5: size decides");

    let mut sorted = vec![b.clone(), c.clone(), a.clone()];
    sorted.sort();
    assert_eq!(sorted, vec![a, c, b], "l7");

    let flat32 = map((1..=32).map(|n| (Term::int(n), Term::int(n))).collect());
    let hamt33 = map((1..=33).map(|n| (Term::int(n), Term::int(n))).collect());
    assert!(matches!(flat32.view(), ReprView::Map(_)), "32 is flat");
    assert!(
        matches!(hamt33.view(), ReprView::HamtMap(_)),
        "33 is hashed"
    );
    assert_eq!(cmp(&flat32, &hamt33), Ordering::Less, "l8");
}

/// OTP `l6_atom_keys = gt`. Two large atom-keyed maps that share every key but
/// one; the name-smallest unique key decides even in the hash-array
/// representation, whose iteration order is neither name nor index order.
#[test]
fn large_atom_keyed_maps_compare_by_key_name() {
    let names: Vec<String> = (0..40).map(|n| format!("l6_key_{n:02}_uniq")).collect();
    // Intern in reverse so the registry index order is the reverse of the
    // name order for this whole run of keys.
    for name in names.iter().rev() {
        let _ = atom(name);
    }

    let build = |skip: &str| {
        map(names
            .iter()
            .filter(|name| name.as_str() != skip)
            .map(|name| (atom(name), Term::int(1)))
            .chain(std::iter::once((atom("l6_filler_uniq"), Term::int(0))))
            .collect())
    };

    let without_first = build(&names[0]);
    let without_last = build(&names[names.len() - 1]);
    assert!(
        matches!(without_first.view(), ReprView::HamtMap(_)),
        "40 entries must take the hash-array representation"
    );
    // `without_last` holds the name-smallest unique key, so it is the lesser.
    assert_eq!(
        cmp(&without_first, &without_last),
        Ordering::Greater,
        "l6: the name-smallest key of the symmetric difference decides"
    );
}

// ---------------------------------------------------------------------------
// The operators -- OTP probes c1..c12
// ---------------------------------------------------------------------------

#[test]
fn comparison_operators_match_otp() {
    let a = map(vec![(atom("a"), Term::int(9))]);
    let b = map(vec![(atom("b"), Term::int(1))]);

    // OTP c1..c4: `A < B` and `A =< B` are true, `A > B` and `A >= B` false.
    // All four read off one `Ordering`, which is what the operators do.
    assert_eq!(a.cmp(&b), Ordering::Less, "c1..c4: the operators' verdict");
    assert!(a < b, "c1: `<`");
    assert!(a <= b, "c2: `=<`");
    assert!(!a.cmp_equiv_eq(&b), "c5: `==`");
    assert_ne!(a, b, "c7: `=:=`");
    assert_eq!(a.clone().min(b.clone()), a, "c9: min");
    assert_eq!(a.clone().max(b.clone()), b, "c8: max");
    assert!(a.cmp_equiv_eq(&map(vec![(atom("a"), Term::int(9))])), "c10");
}

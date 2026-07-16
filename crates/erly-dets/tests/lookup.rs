//! By-key `DetsFile::lookup` over the committed OTP-produced
//! fixtures. Covers a hit, a miss, and multi-hit bag /
//! duplicate_bag keys, plus the exact-equality (`=:=`) contract
//! that distinguishes an integer key from its float lookalike.

use erly_dets::parse;
use erly_etf::Term;
use erly_symbols::Atom;
use std::fs;
use std::path::PathBuf;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

/// set-typical.dets has keypos 1 and integer / atom / binary /
/// tuple keys. A hit returns exactly the one matching object.
#[test]
fn set_lookup_hits_single_object() {
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&Term::SmallInteger(5)).expect("lookup");
    assert_eq!(hits.len(), 1, "set key holds at most one object");
    assert_eq!(hits[0].key, Term::SmallInteger(5));
    assert_eq!(
        hits[0].object,
        Term::Tuple(vec![
            Term::SmallInteger(5),
            atom("epsilon"),
            Term::Integer(12345),
        ])
    );
}

/// A compound (tuple) key resolves under structural equality.
#[test]
fn set_lookup_compound_key() {
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let key = Term::Tuple(vec![atom("compound"), atom("key")]);
    let hits = dets.lookup(&key).expect("lookup");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].key, key);
}

/// A key that is not present returns an empty vector, not an error.
#[test]
fn set_lookup_miss_is_empty() {
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&Term::Integer(9999)).expect("lookup");
    assert!(hits.is_empty(), "absent key yields empty result");
}

/// Exact equality (`=:=`): the integer key 5 must NOT match a float
/// 5.0 lookup. This is the `=:=` vs `==` distinction -- term-order
/// equality would (wrongly) treat 5 and 5.0 as equal.
#[test]
fn set_lookup_is_exact_equality() {
    use erly_etf::EtfFloat;
    let bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let five_point_zero = EtfFloat::try_from(5.0).expect("finite float");
    let hits = dets.lookup(&Term::Float(five_point_zero)).expect("lookup");
    assert!(
        hits.is_empty(),
        "float 5.0 must not match integer key 5 under =:="
    );
}

/// bag-typical.dets: key `one` holds three distinct objects; lookup
/// returns all of them in slot order.
#[test]
fn bag_lookup_returns_all_objects_for_key() {
    let bytes = fs::read(fixture_path("bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("one")).expect("lookup");
    let values: Vec<Term> = hits
        .iter()
        .map(|o| match &o.object {
            Term::Tuple(elems) => elems[1].clone(),
            other => panic!("expected tuple object, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        vec![atom("alpha"), atom("beta"), atom("gamma")],
        "bag key `one` returns its three objects in slot order"
    );

    // Every returned object carries the queried key.
    for hit in &hits {
        assert_eq!(hit.key, atom("one"));
    }
}

/// A bag key holding a single object returns exactly one.
#[test]
fn bag_lookup_single_object_key() {
    let bytes = fs::read(fixture_path("bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("three")).expect("lookup");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].object,
        Term::Tuple(vec![atom("three"), atom("only")])
    );
}

/// duplicate_bag keeps duplicate objects; lookup returns them all,
/// duplicates included, in slot order.
#[test]
fn duplicate_bag_lookup_keeps_duplicates() {
    let bytes = fs::read(fixture_path("duplicate-bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("key3")).expect("lookup");
    assert_eq!(hits.len(), 3, "duplicate_bag retains all three dupes");
    for hit in &hits {
        assert_eq!(hit.object, Term::Tuple(vec![atom("key3"), atom("dupe")]));
    }
}

/// duplicate_bag miss is empty.
#[test]
fn duplicate_bag_lookup_miss_is_empty() {
    let bytes = fs::read(fixture_path("duplicate-bag-typical.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    let hits = dets.lookup(&atom("absent")).expect("lookup");
    assert!(hits.is_empty());
}

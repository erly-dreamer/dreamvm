//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Public ownership and ordering contracts for arbitrary BEAM terms.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use dreamvm_nif::{Decode, Encode, OwnedTerm, TermBuilder, TermRef};

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
struct Point {
    x: i64,
    y: i64,
}

fn assert_send_sync<T: Send + Sync>() {}

struct OwnedOnly(String);

impl Encode for OwnedOnly {
    fn encode(&self, _builder: &mut TermBuilder) {
        panic!("borrowed encoding lost the owned handoff");
    }

    fn encode_owned(self, builder: &mut TermBuilder) {
        self.0.encode_owned(builder);
    }
}

#[derive(Encode)]
enum NestedEvent {
    Item(OwnedOnly),
}

#[derive(Encode)]
struct NestedOwnedValues {
    direct: OwnedOnly,
    optional: Option<OwnedOnly>,
    list: Vec<OwnedOnly>,
    tuple: (OwnedOnly, OwnedOnly),
    hash_map: HashMap<String, OwnedOnly>,
    tree_map: BTreeMap<String, OwnedOnly>,
    event: NestedEvent,
}

#[test]
fn owned_term_round_trips_through_the_public_codec() {
    assert_send_sync::<OwnedTerm>();

    let term = OwnedTerm::encode(&Point { x: 4, y: 9 });
    assert_eq!(term.decode::<Point>(), Ok(Point { x: 4, y: 9 }));

    let copied = term.borrow().to_owned();
    assert_eq!(copied, term);
}

#[test]
fn owned_term_exposes_exact_and_arithmetic_order_separately() {
    let integer = OwnedTerm::encode(&1_i64);
    let float = OwnedTerm::encode(&1.0_f64);

    assert_eq!(integer.cmp(&float), Ordering::Less);
    assert_eq!(integer.cmp_arith(&float), Ordering::Equal);
}

#[test]
fn owned_term_hashes_with_its_exact_equality() {
    let integer = OwnedTerm::encode(&1_i64);
    let same_integer = OwnedTerm::encode(&1_i64);
    let float = OwnedTerm::encode(&1.0_f64);

    let terms = HashSet::from([integer.clone(), same_integer, float.clone()]);
    assert_eq!(terms.len(), 2);
    assert!(terms.contains(&integer));
    assert!(terms.contains(&float));
}

#[test]
fn borrowed_terms_share_exact_and_arithmetic_comparison_without_detaching() {
    let integer = OwnedTerm::encode(&1_i64);
    let same_integer = OwnedTerm::encode(&1_i64);
    let float = OwnedTerm::encode(&1.0_f64);

    let terms =
        HashSet::<TermRef<'_>>::from([integer.borrow(), same_integer.borrow(), float.borrow()]);
    assert_eq!(terms.len(), 2);
    assert!(terms.contains(&integer.borrow()));
    assert!(terms.contains(&float.borrow()));
    assert_eq!(integer.borrow().cmp(&float.borrow()), Ordering::Less);
    assert_eq!(integer.borrow().cmp_arith(&float.borrow()), Ordering::Equal);
}

#[test]
fn owned_encoding_composes_through_derives_and_containers() {
    let mut hash_map = HashMap::new();
    hash_map.insert("hash".to_owned(), OwnedOnly("value".to_owned()));
    let mut tree_map = BTreeMap::new();
    tree_map.insert("tree".to_owned(), OwnedOnly("value".to_owned()));

    let _term = OwnedTerm::encode_owned(NestedOwnedValues {
        direct: OwnedOnly("direct".to_owned()),
        optional: Some(OwnedOnly("optional".to_owned())),
        list: vec![OwnedOnly("list".to_owned())],
        tuple: (
            OwnedOnly("tuple-a".to_owned()),
            OwnedOnly("tuple-b".to_owned()),
        ),
        hash_map,
        tree_map,
        event: NestedEvent::Item(OwnedOnly("event".to_owned())),
    });
}

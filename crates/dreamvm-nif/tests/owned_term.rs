//! Public ownership and ordering contracts for arbitrary BEAM terms.

use std::cmp::Ordering;

use dreamvm_nif::{Decode, Encode, OwnedTerm};

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
struct Point {
    x: i64,
    y: i64,
}

fn assert_send<T: Send>() {}

#[test]
fn owned_term_round_trips_through_the_public_codec() {
    assert_send::<OwnedTerm>();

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

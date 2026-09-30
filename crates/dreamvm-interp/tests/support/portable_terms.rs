//! Portable test inputs and projections of actual selected VM results.

#![allow(dead_code)]

use erly_etf::Term;

pub fn integer(value: i64) -> Term {
    if let Ok(value) = u8::try_from(value) {
        Term::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(value) {
        Term::Integer(value)
    } else {
        dreamvm_test_harness::parse_term_notation(&value.to_string())
            .expect("integer notation must parse")
    }
}

pub fn cons(head: Term, tail: Term) -> Term {
    match tail {
        Term::List { mut elements, tail } => {
            elements.insert(0, head);
            Term::List { elements, tail }
        }
        tail => Term::List {
            elements: vec![head],
            tail: Box::new(tail),
        },
    }
}

pub fn portable(value: dreamvm_term::OwnedTerm) -> Term {
    dreamvm_etf::owned_to_etf(value).expect("selected fixture result must project to ETF")
}

pub fn small_integer(value: &Term) -> Option<i64> {
    match value {
        Term::SmallInteger(value) => Some(i64::from(*value)),
        Term::Integer(value) => Some(i64::from(*value)),
        _ => None,
    }
}

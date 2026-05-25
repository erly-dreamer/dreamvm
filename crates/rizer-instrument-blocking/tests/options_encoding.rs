//! Golden ETF options-encoding tests.
//!
//! Drives [`rizer_instrument_blocking::_internals::encode_allocations_call`] and
//! [`encode_carriers_call`] for each defaulted-vs-set combination of
//! [`AllocationsOptions`] / [`CarriersOptions`] and asserts the resulting
//! `(Module, Function, Args)` triples are exactly what
//! `instrument:allocations/1` / `instrument:carriers/1` expect.
//!
//! Per the scope doc: "no separate oracle file" -- format-decoder bias risk
//! is owned upstream by `rizer-etf`. These tests verify the options-to-RPC
//! mapping (the actual value-add of rizer-instrument-blocking), not ETF
//! round-trips.

use rizer_etf::Term;
use rizer_instrument_blocking::_internals::{encode_allocations_call, encode_carriers_call};
use rizer_instrument_blocking::{AllocationFlags, AllocationsOptions, CarriersOptions};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn extract_map(args: &Term) -> &Vec<(Term, Term)> {
    match args {
        Term::List { elements, .. } => match &elements[0] {
            Term::Map(pairs) => pairs,
            other => panic!("expected map in args[0], got {other:?}"),
        },
        other => panic!("expected list args, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// AllocationsOptions
// ---------------------------------------------------------------------------

#[test]
fn allocations_default_options_empty_map() {
    let env = encode_allocations_call(&AllocationsOptions::default());
    assert_eq!(env.module.as_str(), "instrument");
    assert_eq!(env.function.as_str(), "allocations");
    assert_eq!(env.label, "instrument:allocations");
    let pairs = extract_map(&env.args);
    assert!(pairs.is_empty(), "default options must produce empty map");
}

#[test]
fn allocations_scheduler_ids_only() {
    let env = encode_allocations_call(&AllocationsOptions {
        scheduler_ids: Some(vec![0, 1]),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("scheduler_ids"));
    assert_eq!(
        pairs[0].1,
        list(vec![Term::SmallInteger(0), Term::SmallInteger(1)])
    );
}

#[test]
fn allocations_allocator_types_only() {
    let env = encode_allocations_call(&AllocationsOptions {
        allocator_types: Some(vec![atom("binary_alloc"), atom("eheap_alloc")]),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("allocator_types"));
    assert_eq!(
        pairs[0].1,
        list(vec![atom_term("binary_alloc"), atom_term("eheap_alloc")])
    );
}

#[test]
fn allocations_histogram_start_only() {
    let env = encode_allocations_call(&AllocationsOptions {
        histogram_start: Some(64),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("histogram_start"));
    assert_eq!(pairs[0].1, Term::SmallInteger(64));
}

#[test]
fn allocations_histogram_width_only() {
    let env = encode_allocations_call(&AllocationsOptions {
        histogram_width: Some(10),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("histogram_width"));
    assert_eq!(pairs[0].1, Term::SmallInteger(10));
}

#[test]
fn allocations_flags_per_process() {
    let env = encode_allocations_call(&AllocationsOptions {
        flags: AllocationFlags {
            per_process: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("flags"));
    assert_eq!(pairs[0].1, list(vec![atom_term("per_process")]));
}

#[test]
fn allocations_flags_per_port() {
    let env = encode_allocations_call(&AllocationsOptions {
        flags: AllocationFlags {
            per_port: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("flags"));
    assert_eq!(pairs[0].1, list(vec![atom_term("per_port")]));
}

#[test]
fn allocations_flags_per_mfa() {
    let env = encode_allocations_call(&AllocationsOptions {
        flags: AllocationFlags {
            per_mfa: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("flags"));
    assert_eq!(pairs[0].1, list(vec![atom_term("per_mfa")]));
}

#[test]
fn allocations_flags_per_process_and_per_port() {
    let env = encode_allocations_call(&AllocationsOptions {
        flags: AllocationFlags {
            per_process: true,
            per_port: true,
            per_mfa: false,
        },
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs[0].0, atom_term("flags"));
    assert_eq!(
        pairs[0].1,
        list(vec![atom_term("per_process"), atom_term("per_port")])
    );
}

#[test]
fn allocations_flags_all_three() {
    let env = encode_allocations_call(&AllocationsOptions {
        flags: AllocationFlags {
            per_process: true,
            per_port: true,
            per_mfa: true,
        },
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs[0].0, atom_term("flags"));
    assert_eq!(
        pairs[0].1,
        list(vec![
            atom_term("per_process"),
            atom_term("per_port"),
            atom_term("per_mfa"),
        ])
    );
}

#[test]
fn allocations_all_fields_key_order() {
    let env = encode_allocations_call(&AllocationsOptions {
        scheduler_ids: Some(vec![1]),
        allocator_types: Some(vec![atom("eheap_alloc")]),
        histogram_start: Some(128),
        histogram_width: Some(18),
        flags: AllocationFlags {
            per_process: true,
            per_port: false,
            per_mfa: false,
        },
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 5);
    let keys: Vec<String> = pairs
        .iter()
        .map(|(k, _)| match k {
            Term::Atom(a) => a.as_str().to_string(),
            other => panic!("expected atom key, got {other:?}"),
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            "scheduler_ids",
            "allocator_types",
            "histogram_start",
            "histogram_width",
            "flags",
        ]
    );
}

#[test]
fn allocations_histogram_start_above_255_uses_integer() {
    let env = encode_allocations_call(&AllocationsOptions {
        histogram_start: Some(256),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs[0].1, Term::Integer(256));
}

// ---------------------------------------------------------------------------
// CarriersOptions
// ---------------------------------------------------------------------------

#[test]
fn carriers_default_options_empty_map() {
    let env = encode_carriers_call(&CarriersOptions::default());
    assert_eq!(env.module.as_str(), "instrument");
    assert_eq!(env.function.as_str(), "carriers");
    assert_eq!(env.label, "instrument:carriers");
    let pairs = extract_map(&env.args);
    assert!(pairs.is_empty(), "default options must produce empty map");
}

#[test]
fn carriers_scheduler_ids_only() {
    let env = encode_carriers_call(&CarriersOptions {
        scheduler_ids: Some(vec![2, 3]),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("scheduler_ids"));
    assert_eq!(
        pairs[0].1,
        list(vec![Term::SmallInteger(2), Term::SmallInteger(3)])
    );
}

#[test]
fn carriers_allocator_types_only() {
    let env = encode_carriers_call(&CarriersOptions {
        allocator_types: Some(vec![atom("ll_alloc")]),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("allocator_types"));
    assert_eq!(pairs[0].1, list(vec![atom_term("ll_alloc")]));
}

#[test]
fn carriers_histogram_start_only() {
    let env = encode_carriers_call(&CarriersOptions {
        histogram_start: Some(512),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("histogram_start"));
    // 512 > 255 -> Integer
    assert_eq!(pairs[0].1, Term::Integer(512));
}

#[test]
fn carriers_histogram_width_only() {
    let env = encode_carriers_call(&CarriersOptions {
        histogram_width: Some(14),
        ..Default::default()
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0, atom_term("histogram_width"));
    assert_eq!(pairs[0].1, Term::SmallInteger(14));
}

#[test]
fn carriers_all_fields_key_order() {
    let env = encode_carriers_call(&CarriersOptions {
        scheduler_ids: Some(vec![0]),
        allocator_types: Some(vec![atom("sl_alloc")]),
        histogram_start: Some(512),
        histogram_width: Some(14),
    });
    let pairs = extract_map(&env.args);
    assert_eq!(pairs.len(), 4);
    let keys: Vec<String> = pairs
        .iter()
        .map(|(k, _)| match k {
            Term::Atom(a) => a.as_str().to_string(),
            other => panic!("expected atom key, got {other:?}"),
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            "scheduler_ids",
            "allocator_types",
            "histogram_start",
            "histogram_width",
        ]
    );
}

#[test]
fn args_is_single_element_list_wrapping_map() {
    let env = encode_allocations_call(&AllocationsOptions::default());
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert!(matches!(&elements[0], Term::Map(_)));
        }
        other => panic!("expected list args, got {other:?}"),
    }
}

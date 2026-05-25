//! Golden ETF argument-encoding tests.
//!
//! Drives [`rizer_msacc_blocking::_internals::encode_available_call`],
//! [`encode_start_call`], and [`encode_stats_call`] and asserts the
//! resulting `(Module, Function, Args)` triples are exactly what the
//! corresponding BIFs expect.
//!
//! Per the scope doc: "no separate oracle file" -- format-decoder bias
//! risk is owned upstream by `rizer-etf`. These tests verify the
//! call-to-RPC mapping (the actual value-add of rizer-msacc-blocking).

use rizer_etf::Term;
use rizer_msacc_blocking::_internals::{
    encode_available_call, encode_start_call, encode_stats_call,
};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

// ---------------------------------------------------------------------------
// available/0
// ---------------------------------------------------------------------------

#[test]
fn available_encodes_module_function() {
    let env = encode_available_call();
    assert_eq!(env.module.as_str(), "msacc");
    assert_eq!(env.function.as_str(), "available");
    assert_eq!(env.label, "msacc:available");
}

#[test]
fn available_args_is_nil() {
    let env = encode_available_call();
    assert_eq!(env.args, Term::Nil, "available/0 args must be Nil");
}

// ---------------------------------------------------------------------------
// start/1 -- small integer path (Tmo <= 255)
// ---------------------------------------------------------------------------

#[test]
fn start_100ms_encodes_small_integer() {
    let env = encode_start_call(100);
    assert_eq!(env.module.as_str(), "msacc");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.label, "msacc:start");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1, "start/1 takes exactly one arg");
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::SmallInteger(100));
        }
        other => panic!("expected List args, got {other:?}"),
    }
}

#[test]
fn start_255ms_boundary_is_small_integer() {
    let env = encode_start_call(255);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::SmallInteger(255));
        }
        other => panic!("expected List args, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// start/1 -- regular integer path (Tmo > 255)
// ---------------------------------------------------------------------------

#[test]
fn start_60000ms_encodes_integer() {
    let env = encode_start_call(60_000);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(
                elements[0],
                Term::Integer(60_000),
                "60 000 > 255 must be Integer, not SmallInteger"
            );
        }
        other => panic!("expected List args, got {other:?}"),
    }
}

#[test]
fn start_256ms_is_integer_not_small() {
    let env = encode_start_call(256);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Integer(256));
        }
        other => panic!("expected List args, got {other:?}"),
    }
}

#[test]
fn start_1000ms_encodes_integer() {
    let env = encode_start_call(1_000);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Integer(1_000));
        }
        other => panic!("expected List args, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// start/1 -- big integer path (Tmo > i32::MAX)
// ---------------------------------------------------------------------------

#[test]
fn start_over_i32_max_encodes_bigint() {
    // Values above i32::MAX (~2.1 billion ms, ~25 days) must encode as
    // Term::BigInt rather than Integer. In practice no caller passes windows
    // this large, but the code must stay correct rather than panic.
    let over_i32_max: u64 = (i32::MAX as u64) + 1;
    let env = encode_start_call(over_i32_max);
    match &env.args {
        Term::List { elements, .. } => {
            assert!(
                matches!(elements[0], Term::BigInt(_)),
                "value > i32::MAX must encode as BigInt, got {:?}",
                elements[0]
            );
        }
        other => panic!("expected List args, got {other:?}"),
    }
}

#[test]
fn start_over_i32_max_bigint_is_positive_with_correct_value() {
    // Verify the BigInt digits round-trip back to the expected integer.
    use rizer_etf::Sign;
    let value: u64 = (i32::MAX as u64) + 1; // 2_147_483_648
    let env = encode_start_call(value);
    match &env.args {
        Term::List { elements, .. } => match &elements[0] {
            Term::BigInt(b) => {
                assert_eq!(b.sign, Sign::Positive, "BigInt must be positive");
                // Reconstruct the u64 from little-endian digits.
                let reconstructed: u64 = b
                    .digits
                    .iter()
                    .enumerate()
                    .fold(0u64, |acc, (i, &byte)| acc | ((byte as u64) << (8 * i)));
                assert_eq!(
                    reconstructed, value,
                    "BigInt digits must encode the original value"
                );
            }
            other => panic!("expected BigInt, got {other:?}"),
        },
        other => panic!("expected List args, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// stats/0
// ---------------------------------------------------------------------------

#[test]
fn stats_encodes_module_function() {
    let env = encode_stats_call();
    assert_eq!(env.module.as_str(), "msacc");
    assert_eq!(env.function.as_str(), "stats");
    assert_eq!(env.label, "msacc:stats");
}

#[test]
fn stats_args_is_nil() {
    let env = encode_stats_call();
    assert_eq!(env.args, Term::Nil, "stats/0 args must be Nil");
}

// ---------------------------------------------------------------------------
// args list shape invariant
// ---------------------------------------------------------------------------

#[test]
fn start_args_is_single_element_list_with_nil_tail() {
    let env = encode_start_call(100);
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "args list tail must be Nil (proper list)"
            );
            // Verify the atom-module cross-check.
            assert_eq!(env.module, Atom::from_utf8(b"msacc").unwrap());
            assert_eq!(env.function, Atom::from_utf8(b"start").unwrap());
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn available_and_stats_envelope_modules_match() {
    let a = encode_available_call();
    let s = encode_stats_call();
    assert_eq!(a.module, s.module, "both call msacc module");
    assert_ne!(a.function, s.function, "different functions");
    // both have Nil args
    assert_eq!(a.args, Term::Nil);
    assert_eq!(s.args, Term::Nil);
    // Quick spot-check: we're using atom_term helper correctly
    let _ = atom_term("msacc"); // exercises the helper without lint warning
}

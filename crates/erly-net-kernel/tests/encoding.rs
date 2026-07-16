//! Unit tests for `net_kernel` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. The four query BIFs are no-arg; the args list must be
//! `Term::Nil`. The two mutation BIFs (`set_net_ticktime`, `allow`) take
//! typed arguments; their encoders are covered in their own section below.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `NetKernelClient`. Lifecycle and real-OTP
//! integration tests live in `erly-net-kernel-blocking`.

use erly_etf::Term;
use erly_net_kernel::{
    RpcEnvelope, encode_allow_call, encode_allowed_call, encode_get_net_ticktime_call,
    encode_get_state_call, encode_nodename_call, encode_set_net_ticktime_call,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// nodename
// ---------------------------------------------------------------------------

#[test]
fn nodename_module_and_function() {
    let env = encode_nodename_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "nodename");
}

#[test]
fn nodename_args_is_nil() {
    let env = encode_nodename_call();
    assert_eq!(env.args, Term::Nil, "nodename/0 takes no args");
}

#[test]
fn nodename_label() {
    let env = encode_nodename_call();
    assert_eq!(env.label, "net_kernel:nodename");
}

// ---------------------------------------------------------------------------
// get_state
// ---------------------------------------------------------------------------

#[test]
fn get_state_module_and_function() {
    let env = encode_get_state_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "get_state");
}

#[test]
fn get_state_args_is_nil() {
    let env = encode_get_state_call();
    assert_eq!(env.args, Term::Nil, "get_state/0 takes no args");
}

#[test]
fn get_state_label() {
    let env = encode_get_state_call();
    assert_eq!(env.label, "net_kernel:get_state");
}

// ---------------------------------------------------------------------------
// get_net_ticktime
// ---------------------------------------------------------------------------

#[test]
fn get_net_ticktime_module_and_function() {
    let env = encode_get_net_ticktime_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "get_net_ticktime");
}

#[test]
fn get_net_ticktime_args_is_nil() {
    let env = encode_get_net_ticktime_call();
    assert_eq!(env.args, Term::Nil, "get_net_ticktime/0 takes no args");
}

#[test]
fn get_net_ticktime_label() {
    let env = encode_get_net_ticktime_call();
    assert_eq!(env.label, "net_kernel:get_net_ticktime");
}

// ---------------------------------------------------------------------------
// allowed
// ---------------------------------------------------------------------------

#[test]
fn allowed_module_and_function() {
    let env = encode_allowed_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "allowed");
}

#[test]
fn allowed_args_is_nil() {
    let env = encode_allowed_call();
    assert_eq!(env.args, Term::Nil, "allowed/0 takes no args");
}

#[test]
fn allowed_label() {
    let env = encode_allowed_call();
    assert_eq!(env.label, "net_kernel:allowed");
}

#[test]
fn allowed_envelope_is_clone() {
    let env: RpcEnvelope = encode_allowed_call();
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// Distinct encoders: module/function combinations differ
// ---------------------------------------------------------------------------

#[test]
fn four_encoders_produce_distinct_function_names() {
    let e1 = encode_nodename_call();
    let e2 = encode_get_state_call();
    let e3 = encode_get_net_ticktime_call();
    let e4 = encode_allowed_call();
    for e in &[&e1, &e2, &e3, &e4] {
        assert_eq!(e.module.as_str(), "net_kernel");
    }
    // All four function names are distinct.
    let fns = [
        e1.function.as_str(),
        e2.function.as_str(),
        e3.function.as_str(),
        e4.function.as_str(),
    ];
    for i in 0..fns.len() {
        for j in (i + 1)..fns.len() {
            assert_ne!(
                fns[i], fns[j],
                "encoders {i} and {j} must have distinct function names"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn nodename_envelope_is_clone() {
    let env: RpcEnvelope = encode_nodename_call();
    let _clone = env.clone();
}

#[test]
fn get_state_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_state_call();
    let _clone = env.clone();
}

#[test]
fn get_net_ticktime_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_net_ticktime_call();
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// set_net_ticktime
// ---------------------------------------------------------------------------

#[test]
fn set_net_ticktime_module_and_function() {
    let env = encode_set_net_ticktime_call(65, 5);
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "set_net_ticktime");
}

#[test]
fn set_net_ticktime_args_is_two_element_list() {
    let env = encode_set_net_ticktime_call(65, 5);
    match env.args {
        Term::List { elements, tail } => {
            assert_eq!(
                elements,
                vec![Term::SmallInteger(65), Term::SmallInteger(5)]
            );
            assert_eq!(*tail, Term::Nil);
        }
        other => panic!("expected a two-element list, got {other:?}"),
    }
}

#[test]
fn set_net_ticktime_label() {
    let env = encode_set_net_ticktime_call(65, 5);
    assert_eq!(env.label, "net_kernel:set_net_ticktime");
}

#[test]
fn set_net_ticktime_small_values_use_small_integer() {
    let env = encode_set_net_ticktime_call(60, 0);
    match env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::SmallInteger(60));
            assert_eq!(elements[1], Term::SmallInteger(0));
        }
        other => panic!("expected a list, got {other:?}"),
    }
}

#[test]
fn set_net_ticktime_mid_range_value_uses_integer() {
    // 300 exceeds u8::MAX (255) but fits i32.
    let env = encode_set_net_ticktime_call(300, 60);
    match env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Integer(300));
        }
        other => panic!("expected a list, got {other:?}"),
    }
}

#[test]
fn set_net_ticktime_large_value_uses_bigint() {
    // 5_000_000_000 exceeds i32::MAX; must encode as BigInt.
    let env = encode_set_net_ticktime_call(5_000_000_000, 60);
    match env.args {
        Term::List { elements, .. } => match &elements[0] {
            Term::BigInt(big) => {
                assert_eq!(big.sign, erly_etf::Sign::Positive);
                // 5_000_000_000 = 0x12A05F200 -> LE bytes [0x00, 0xF2, 0x05, 0x2A, 0x01]
                assert_eq!(big.digits, vec![0x00, 0xF2, 0x05, 0x2A, 0x01]);
            }
            other => panic!("expected BigInt, got {other:?}"),
        },
        other => panic!("expected a list, got {other:?}"),
    }
}

#[test]
fn set_net_ticktime_envelope_is_clone() {
    let env: RpcEnvelope = encode_set_net_ticktime_call(65, 5);
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// allow
// ---------------------------------------------------------------------------

#[test]
fn allow_module_and_function() {
    let env = encode_allow_call(vec![]);
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "allow");
}

#[test]
fn allow_empty_nodes_args_is_singleton_nil_list() {
    // allow([]) -- the single argument is the empty list.
    let env = encode_allow_call(vec![]);
    match env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements, vec![Term::Nil]);
            assert_eq!(*tail, Term::Nil);
        }
        other => panic!("expected a one-element list, got {other:?}"),
    }
}

#[test]
fn allow_nonempty_nodes_args_preserves_order() {
    let nodes = vec![Atom::known("a@host"), Atom::known("b@host")];
    let env = encode_allow_call(nodes);
    match env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert_eq!(*tail, Term::Nil);
            match &elements[0] {
                Term::List {
                    elements: inner,
                    tail: inner_tail,
                } => {
                    assert_eq!(
                        inner,
                        &vec![
                            Term::Atom(Atom::known("a@host")),
                            Term::Atom(Atom::known("b@host")),
                        ]
                    );
                    assert_eq!(**inner_tail, Term::Nil);
                }
                other => panic!("expected inner node-atom list, got {other:?}"),
            }
        }
        other => panic!("expected a one-element list, got {other:?}"),
    }
}

#[test]
fn allow_label() {
    let env = encode_allow_call(vec![]);
    assert_eq!(env.label, "net_kernel:allow");
}

#[test]
fn allow_envelope_is_clone() {
    let env: RpcEnvelope = encode_allow_call(vec![]);
    let _clone = env.clone();
}

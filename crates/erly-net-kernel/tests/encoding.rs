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
    Active, InetOpt, Pid, RpcEnvelope, encode_allow_call, encode_allowed_call,
    encode_dflag_unicode_io_call, encode_get_net_ticktime_call, encode_get_state_call,
    encode_nodename_call, encode_set_net_ticktime_call, encode_setopts_call,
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
// dflag_unicode_io
// ---------------------------------------------------------------------------

#[test]
fn dflag_unicode_io_module_and_function() {
    let pid = Pid::new(Atom::known("peer@host"), 0, 42, 1);
    let env = encode_dflag_unicode_io_call(pid);
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "dflag_unicode_io");
}

#[test]
fn dflag_unicode_io_args_is_singleton_pid_list() {
    let pid = Pid::new(Atom::known("peer@host"), 35, 7, 2);
    let env = encode_dflag_unicode_io_call(pid.clone());
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert_eq!(elements[0], Term::Pid(pid));
            assert!(matches!(tail.as_ref(), Term::Nil));
        }
        other => panic!("expected a one-element list, got {other:?}"),
    }
}

#[test]
fn dflag_unicode_io_label() {
    let pid = Pid::new(Atom::known("peer@host"), 0, 0, 1);
    let env = encode_dflag_unicode_io_call(pid);
    assert_eq!(env.label, "net_kernel:dflag_unicode_io");
}

#[test]
fn dflag_unicode_io_envelope_is_clone() {
    let pid = Pid::new(Atom::known("peer@host"), 0, 0, 1);
    let env: RpcEnvelope = encode_dflag_unicode_io_call(pid);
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
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(
                elements.as_slice(),
                &[Term::SmallInteger(65), Term::SmallInteger(5)]
            );
            assert!(matches!(tail.as_ref(), Term::Nil));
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
    match &env.args {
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
    match &env.args {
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
    match &env.args {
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
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.as_slice(), &[Term::Nil]);
            assert!(matches!(tail.as_ref(), Term::Nil));
        }
        other => panic!("expected a one-element list, got {other:?}"),
    }
}

#[test]
fn allow_nonempty_nodes_args_preserves_order() {
    let nodes = vec![Atom::known("a@host"), Atom::known("b@host")];
    let env = encode_allow_call(nodes);
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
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

// ---------------------------------------------------------------------------
// setopts
// ---------------------------------------------------------------------------

#[test]
fn setopts_module_and_function() {
    let env = encode_setopts_call(Atom::known("new"), &[]);
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "setopts");
}

#[test]
fn setopts_label() {
    let env = encode_setopts_call(Atom::known("new"), &[]);
    assert_eq!(env.label, "net_kernel:setopts");
}

/// `setopts(new, [{nodelay, true}])` -- args is `[new, [{nodelay, true}]]`.
#[test]
fn setopts_new_args_shape() {
    let env = encode_setopts_call(Atom::known("new"), &[InetOpt::NoDelay(true)]);
    match &env.args {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements.len(), 2, "setopts/2 takes two args");
            // First arg: the `new` target atom.
            assert_eq!(elements[0], Term::Atom(Atom::known("new")));
            // Second arg: the option list `[{nodelay, true}]`.
            match &elements[1] {
                Term::List {
                    elements: opts,
                    tail: opts_tail,
                } => {
                    assert_eq!(**opts_tail, Term::Nil);
                    assert_eq!(opts.len(), 1);
                    assert_eq!(
                        opts[0],
                        Term::Tuple(vec![
                            Term::Atom(Atom::known("nodelay")),
                            Term::Atom(Atom::known("true")),
                        ])
                    );
                }
                other => panic!("expected an option list, got {other:?}"),
            }
        }
        other => panic!("expected a two-element list, got {other:?}"),
    }
}

/// `setopts(somenode, [{active, once}, {buffer, 65536}])` -- the node atom is
/// the first arg and the option list carries the encoded options.
#[test]
fn setopts_named_node_args_shape() {
    let env = encode_setopts_call(
        Atom::known("peer@host"),
        &[InetOpt::Active(Active::Once), InetOpt::Buffer(65536)],
    );
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Atom(Atom::known("peer@host")));
            match &elements[1] {
                Term::List { elements: opts, .. } => {
                    assert_eq!(opts.len(), 2);
                    assert_eq!(
                        opts[0],
                        Term::Tuple(vec![
                            Term::Atom(Atom::known("active")),
                            Term::Atom(Atom::known("once")),
                        ])
                    );
                    // {buffer, 65536} -- the value is an integer term.
                    match &opts[1] {
                        Term::Tuple(fields) => {
                            assert_eq!(fields[0], Term::Atom(Atom::known("buffer")));
                        }
                        other => panic!("expected a {{buffer, _}} tuple, got {other:?}"),
                    }
                }
                other => panic!("expected an option list, got {other:?}"),
            }
        }
        other => panic!("expected a two-element list, got {other:?}"),
    }
}

/// An empty option list encodes as the empty list `[]` (`Term::Nil`).
#[test]
fn setopts_empty_opts_is_nil_second_arg() {
    let env = encode_setopts_call(Atom::known("peer@host"), &[]);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[1], Term::Nil, "empty opts encode as []");
        }
        other => panic!("expected a list, got {other:?}"),
    }
}

#[test]
fn setopts_envelope_is_clone() {
    let env: RpcEnvelope = encode_setopts_call(Atom::known("new"), &[InetOpt::NoDelay(true)]);
    let _clone = env.clone();
}

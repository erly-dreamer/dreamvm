//! Golden ETF argument-encoding tests.
//!
//! Drives the encode_* functions from `_internals` and asserts the
//! resulting `(Module, Function, Args)` triples are exactly what the
//! corresponding BIFs expect.
//!
//! These tests verify the call-to-RPC mapping (the actual value-add of
//! erly-cprof-blocking). Wire-format oracle lives in erly-cprof / erly-etf.

use erly_cprof_blocking::_internals::{
    encode_analyse0_call, encode_analyse1_call, encode_analyse2_call, encode_pause_call,
    encode_restart_call, encode_restart_scoped_call, encode_sleep_call, encode_start_call,
    encode_stop_call, encode_stop_scoped_call,
};
use erly_cprof_blocking::CprofScope;
use erly_etf::Term;
use erly_symbols::Atom;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

// ---------------------------------------------------------------------------
// start/0 (CprofScope::All)
// ---------------------------------------------------------------------------

#[test]
fn start_all_encodes_cprof_start_no_args() {
    let env = encode_start_call(&CprofScope::All).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.args, Term::Nil, "start/0 args must be Nil");
    assert_eq!(env.label, "cprof:start/0");
}

// ---------------------------------------------------------------------------
// start/1 (CprofScope::Module)
// ---------------------------------------------------------------------------

#[test]
fn start_module_encodes_single_atom_arg() {
    let m = Atom::known("lists");
    let env = encode_start_call(&CprofScope::Module(m.clone())).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.label, "cprof:start/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// start/2 (CprofScope::Function)
// ---------------------------------------------------------------------------

#[test]
fn start_function_encodes_two_atom_args() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_start_call(&CprofScope::Function(m.clone(), f.clone())).unwrap();
    assert_eq!(env.label, "cprof:start/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// start/3 (CprofScope::Mfa)
// ---------------------------------------------------------------------------

#[test]
fn start_mfa_encodes_module_function_arity() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_start_call(&CprofScope::Mfa(m.clone(), f.clone(), 1)).unwrap();
    assert_eq!(env.label, "cprof:start/3");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 3);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
            assert_eq!(elements[2], Term::SmallInteger(1));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn start_mfa_arity_zero_encodes_small_integer_zero() {
    let env = encode_start_call(&CprofScope::Mfa(Atom::known("m"), Atom::known("f"), 0)).unwrap();
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[2], Term::SmallInteger(0));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn start_mfa_arity_255_encodes_small_integer_255() {
    // 255 is the maximum arity that encodes without truncation.
    let env = encode_start_call(&CprofScope::Mfa(Atom::known("m"), Atom::known("f"), 255)).unwrap();
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[2], Term::SmallInteger(255));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn start_mfa_arity_over_255_returns_typed_error() {
    // `cprof:start/3` wire arity is a `SMALL_INTEGER` (0..=255). Values
    // beyond 255 surface a typed `WireEncodeError::ArityOutOfRange`
    // instead of silently truncating via `as u8`.
    use erly_cprof_blocking::WireEncodeError;
    let err = encode_start_call(&CprofScope::Mfa(Atom::known("m"), Atom::known("f"), 256))
        .expect_err("arity 256 must error");
    assert_eq!(err, WireEncodeError::ArityOutOfRange { arity: 256 });

    let err = encode_start_call(&CprofScope::Mfa(
        Atom::known("m"),
        Atom::known("f"),
        u32::MAX,
    ))
    .expect_err("u32::MAX arity must error");
    assert_eq!(err, WireEncodeError::ArityOutOfRange { arity: u32::MAX });
}

// ---------------------------------------------------------------------------
// start/1 (CprofScope::OnLoad) -- singleton-tuple {on_load} arg
// ---------------------------------------------------------------------------

/// `CprofScope::OnLoad` encodes `cprof:start({on_load})`.
///
/// OTP `cprof.erl:92-93`: `start({FuncSpec}) -> tr(FuncSpec, true)`.
/// The call is `cprof:start/1` with the singleton tuple `{on_load}` as the
/// argument. On the RPC wire that becomes an arg list `[{on_load}]`.
#[test]
fn start_on_load_encodes_cprof_start_with_singleton_on_load_tuple() {
    let env = encode_start_call(&CprofScope::OnLoad).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.label, "cprof:start/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1, "arg list must have one element");
            assert!(matches!(tail.as_ref(), Term::Nil));
            match &elements[0] {
                Term::Tuple(fields) => {
                    assert_eq!(fields.len(), 1, "arg must be a 1-tuple");
                    assert_eq!(fields[0], atom_term("on_load"));
                }
                other => panic!("expected 1-tuple {{on_load}}, got {other:?}"),
            }
        }
        other => panic!("expected List arg, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// pause/* -- shares CprofScope's arity mapping with start/*
// ---------------------------------------------------------------------------

#[test]
fn pause_all_encodes_cprof_pause_no_args() {
    let env = encode_pause_call(&CprofScope::All).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "pause");
    assert_eq!(env.args, Term::Nil, "pause/0 args must be Nil");
    assert_eq!(env.label, "cprof:pause/0");
}

#[test]
fn pause_module_encodes_single_atom_arg() {
    let m = Atom::known("lists");
    let env = encode_pause_call(&CprofScope::Module(m.clone())).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "pause");
    assert_eq!(env.label, "cprof:pause/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn pause_function_encodes_two_atom_args() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_pause_call(&CprofScope::Function(m.clone(), f.clone())).unwrap();
    assert_eq!(env.label, "cprof:pause/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn pause_mfa_encodes_module_function_arity() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_pause_call(&CprofScope::Mfa(m.clone(), f.clone(), 1)).unwrap();
    assert_eq!(env.label, "cprof:pause/3");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 3);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
            assert_eq!(elements[2], Term::SmallInteger(1));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn pause_mfa_arity_over_255_returns_typed_error() {
    // `cprof:pause/3` wire arity is a `SMALL_INTEGER` (0..=255), identical
    // to `start/3`; values beyond 255 surface a typed
    // `WireEncodeError::ArityOutOfRange` instead of truncating via `as u8`.
    use erly_cprof_blocking::WireEncodeError;
    let err = encode_pause_call(&CprofScope::Mfa(Atom::known("m"), Atom::known("f"), 256))
        .expect_err("arity 256 must error");
    assert_eq!(err, WireEncodeError::ArityOutOfRange { arity: 256 });
}

/// `CprofScope::OnLoad` encodes `cprof:pause({on_load})`.
///
/// OTP `cprof.erl:268-269`: `pause({FuncSpec}) -> tr(FuncSpec, pause)`.
/// The call is `cprof:pause/1` with the singleton tuple `{on_load}` as the
/// argument. On the RPC wire that becomes an arg list `[{on_load}]`.
#[test]
fn pause_on_load_encodes_cprof_pause_with_singleton_on_load_tuple() {
    let env = encode_pause_call(&CprofScope::OnLoad).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "pause");
    assert_eq!(env.label, "cprof:pause/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1, "arg list must have one element");
            assert!(matches!(tail.as_ref(), Term::Nil));
            match &elements[0] {
                Term::Tuple(fields) => {
                    assert_eq!(fields.len(), 1, "arg must be a 1-tuple");
                    assert_eq!(fields[0], atom_term("on_load"));
                }
                other => panic!("expected 1-tuple {{on_load}}, got {other:?}"),
            }
        }
        other => panic!("expected List arg, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// stop/0
// ---------------------------------------------------------------------------

#[test]
fn stop_encodes_cprof_stop_no_args() {
    let env = encode_stop_call();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "cprof:stop/0");
}

// ---------------------------------------------------------------------------
// restart/0
// ---------------------------------------------------------------------------

#[test]
fn restart_encodes_cprof_restart_no_args() {
    let env = encode_restart_call();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "restart");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "cprof:restart/0");
}

// ---------------------------------------------------------------------------
// scoped stop/* -- shares CprofScope's arity mapping with start/*
// ---------------------------------------------------------------------------

#[test]
fn stop_scoped_all_encodes_cprof_stop_no_args() {
    // All -> stop/0, identical to the unscoped encode_stop_call (mirrors
    // how CprofScope::All maps to start/0).
    let env = encode_stop_scoped_call(&CprofScope::All).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.args, Term::Nil, "stop/0 args must be Nil");
    assert_eq!(env.label, "cprof:stop/0");
}

#[test]
fn stop_scoped_module_encodes_single_atom_arg() {
    let m = Atom::known("lists");
    let env = encode_stop_scoped_call(&CprofScope::Module(m.clone())).unwrap();
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.label, "cprof:stop/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn stop_scoped_function_encodes_two_atom_args() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_stop_scoped_call(&CprofScope::Function(m.clone(), f.clone())).unwrap();
    assert_eq!(env.label, "cprof:stop/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn stop_scoped_mfa_encodes_module_function_arity() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_stop_scoped_call(&CprofScope::Mfa(m.clone(), f.clone(), 1)).unwrap();
    assert_eq!(env.label, "cprof:stop/3");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 3);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
            assert_eq!(elements[2], Term::SmallInteger(1));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn stop_scoped_on_load_encodes_singleton_on_load_tuple() {
    // OTP `cprof.erl:152-153`: `stop({FuncSpec}) -> tr(FuncSpec, false)`.
    let env = encode_stop_scoped_call(&CprofScope::OnLoad).unwrap();
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.label, "cprof:stop/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            match &elements[0] {
                Term::Tuple(fields) => {
                    assert_eq!(fields.len(), 1);
                    assert_eq!(fields[0], atom_term("on_load"));
                }
                other => panic!("expected 1-tuple {{on_load}}, got {other:?}"),
            }
        }
        other => panic!("expected List arg, got {other:?}"),
    }
}

#[test]
fn stop_scoped_mfa_arity_over_255_returns_typed_error() {
    use erly_cprof_blocking::WireEncodeError;
    let err = encode_stop_scoped_call(&CprofScope::Mfa(Atom::known("m"), Atom::known("f"), 256))
        .expect_err("arity 256 must error");
    assert_eq!(err, WireEncodeError::ArityOutOfRange { arity: 256 });
}

// ---------------------------------------------------------------------------
// scoped restart/* -- shares CprofScope's arity mapping with start/*
// ---------------------------------------------------------------------------

#[test]
fn restart_scoped_all_encodes_cprof_restart_no_args() {
    // All -> restart/0, identical to the unscoped encode_restart_call.
    let env = encode_restart_scoped_call(&CprofScope::All).unwrap();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "restart");
    assert_eq!(env.args, Term::Nil, "restart/0 args must be Nil");
    assert_eq!(env.label, "cprof:restart/0");
}

#[test]
fn restart_scoped_module_encodes_single_atom_arg() {
    let m = Atom::known("lists");
    let env = encode_restart_scoped_call(&CprofScope::Module(m.clone())).unwrap();
    assert_eq!(env.function.as_str(), "restart");
    assert_eq!(env.label, "cprof:restart/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn restart_scoped_function_encodes_two_atom_args() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_restart_scoped_call(&CprofScope::Function(m.clone(), f.clone())).unwrap();
    assert_eq!(env.label, "cprof:restart/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn restart_scoped_mfa_encodes_module_function_arity() {
    let m = Atom::known("lists");
    let f = Atom::known("sort");
    let env = encode_restart_scoped_call(&CprofScope::Mfa(m.clone(), f.clone(), 1)).unwrap();
    assert_eq!(env.label, "cprof:restart/3");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 3);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Atom(m));
            assert_eq!(elements[1], Term::Atom(f));
            assert_eq!(elements[2], Term::SmallInteger(1));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn restart_scoped_on_load_encodes_singleton_on_load_tuple() {
    // OTP `cprof.erl:207-208`: `restart({FuncSpec}) -> tr(FuncSpec, restart)`.
    let env = encode_restart_scoped_call(&CprofScope::OnLoad).unwrap();
    assert_eq!(env.function.as_str(), "restart");
    assert_eq!(env.label, "cprof:restart/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            match &elements[0] {
                Term::Tuple(fields) => {
                    assert_eq!(fields.len(), 1);
                    assert_eq!(fields[0], atom_term("on_load"));
                }
                other => panic!("expected 1-tuple {{on_load}}, got {other:?}"),
            }
        }
        other => panic!("expected List arg, got {other:?}"),
    }
}

#[test]
fn restart_scoped_mfa_arity_over_255_returns_typed_error() {
    use erly_cprof_blocking::WireEncodeError;
    let err = encode_restart_scoped_call(&CprofScope::Mfa(Atom::known("m"), Atom::known("f"), 256))
        .expect_err("arity 256 must error");
    assert_eq!(err, WireEncodeError::ArityOutOfRange { arity: 256 });
}

// ---------------------------------------------------------------------------
// analyse/0
// ---------------------------------------------------------------------------

#[test]
fn analyse0_encodes_cprof_analyse_no_args() {
    let env = encode_analyse0_call();
    assert_eq!(env.module.as_str(), "cprof");
    assert_eq!(env.function.as_str(), "analyse");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "cprof:analyse/0");
}

// ---------------------------------------------------------------------------
// analyse/1
// ---------------------------------------------------------------------------

#[test]
fn analyse1_small_limit_encodes_small_integer() {
    let env = encode_analyse1_call(1);
    assert_eq!(env.label, "cprof:analyse/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::SmallInteger(1));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn analyse1_large_limit_encodes_integer() {
    let env = encode_analyse1_call(1000);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Integer(1000));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// analyse/2
// ---------------------------------------------------------------------------

#[test]
fn analyse2_encodes_module_atom_and_limit() {
    let m = Atom::known("lists");
    let env = encode_analyse2_call(&m, 1);
    assert_eq!(env.label, "cprof:analyse/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], atom_term("lists"));
            assert_eq!(elements[1], Term::SmallInteger(1));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// analyse/1 and analyse/2 -- limit > i32::MAX must encode as BigInt
// ---------------------------------------------------------------------------

#[test]
fn analyse1_limit_above_i32_max_encodes_as_bigint() {
    // 3_000_000_000 > i32::MAX (2_147_483_647); the old code silently
    // truncated via `as i32`, producing a negative INTEGER_EXT that OTP's
    // cprof:analyse/1 treats as "include everything" (not the caller's intent).
    let limit: u32 = 3_000_000_000;
    let env = encode_analyse1_call(limit);
    match &env.args {
        Term::List { elements, .. } => match &elements[0] {
            Term::BigInt(b) => {
                assert_eq!(b.sign, erly_etf::Sign::Positive, "BigInt must be positive");
                // Reconstruct the u32 value from little-endian digits.
                let mut reconstructed: u64 = 0;
                for (i, byte) in b.digits.iter().enumerate() {
                    reconstructed |= (*byte as u64) << (8 * i);
                }
                assert_eq!(
                    reconstructed, limit as u64,
                    "BigInt must encode the exact value"
                );
            }
            other => panic!(
                "expected Term::BigInt for limit {limit}, got {other:?} \
                 (the old `as i32` truncation produces a negative Integer)"
            ),
        },
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn analyse2_limit_above_i32_max_encodes_as_bigint() {
    let limit: u32 = 3_000_000_000;
    let m = Atom::known("my_app");
    let env = encode_analyse2_call(&m, limit);
    match &env.args {
        Term::List { elements, .. } => match &elements[1] {
            Term::BigInt(b) => {
                assert_eq!(b.sign, erly_etf::Sign::Positive);
                let mut reconstructed: u64 = 0;
                for (i, byte) in b.digits.iter().enumerate() {
                    reconstructed |= (*byte as u64) << (8 * i);
                }
                assert_eq!(reconstructed, limit as u64);
            }
            other => panic!("expected Term::BigInt for limit {limit}, got {other:?}"),
        },
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// timer:sleep/1
// ---------------------------------------------------------------------------

#[test]
fn sleep_100ms_encodes_timer_sleep_small_integer() {
    let env = encode_sleep_call(100);
    assert_eq!(env.module.as_str(), "timer");
    assert_eq!(env.function.as_str(), "sleep");
    assert_eq!(env.label, "timer:sleep/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::SmallInteger(100));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn sleep_5000ms_encodes_integer() {
    let env = encode_sleep_call(5000);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Integer(5000));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn sleep_255ms_boundary_is_small_integer() {
    let env = encode_sleep_call(255);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::SmallInteger(255));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn sleep_256ms_is_integer_not_small() {
    let env = encode_sleep_call(256);
    match &env.args {
        Term::List { elements, .. } => {
            assert_eq!(elements[0], Term::Integer(256));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

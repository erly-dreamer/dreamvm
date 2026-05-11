//! Golden ETF argument-encoding tests.
//!
//! Drives the encode_* functions from `_internals` and asserts the
//! resulting `(Module, Function, Args)` triples are exactly what the
//! corresponding BIFs expect.
//!
//! These tests verify the call-to-RPC mapping (the actual value-add of
//! rizer-eprof-live). Wire-format oracle lives in rizer-eprof / rizer-etf.

use rizer_eprof_live::_internals::{
    encode_analyze_call, encode_delete_file_call, encode_eprof_start_call, encode_eprof_stop_call,
    encode_log_call, encode_read_file_call, encode_sleep_call, encode_start_profiling_call,
    encode_stop_profiling_call,
};
use rizer_eprof_live::EprofScope;
use rizer_etf::Term;
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

// ---------------------------------------------------------------------------
// eprof:start/0
// ---------------------------------------------------------------------------

#[test]
fn eprof_start_encodes_eprof_start_no_args() {
    let env = encode_eprof_start_call();
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.args, Term::Nil, "start/0 args must be Nil");
    assert_eq!(env.label, "eprof:start/0");
}

// ---------------------------------------------------------------------------
// eprof:stop/0
// ---------------------------------------------------------------------------

#[test]
fn eprof_stop_encodes_eprof_stop_no_args() {
    let env = encode_eprof_stop_call();
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "eprof:stop/0");
}

// ---------------------------------------------------------------------------
// eprof:log/1
// ---------------------------------------------------------------------------

#[test]
fn log_encodes_eprof_log_with_binary_path() {
    let path = b"/tmp/rizer_eprof_live.log";
    let env = encode_log_call(path);
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "log");
    assert_eq!(env.label, "eprof:log/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Binary(path.to_vec()));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/1 -- All scope
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_all_encodes_empty_rootset() {
    let env = encode_start_profiling_call(&EprofScope::All);
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "start_profiling");
    assert_eq!(env.label, "eprof:start_profiling/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1, "outer arg list must have one element");
            assert!(matches!(tail.as_ref(), Term::Nil));
            // Inner rootset: empty list (Nil)
            assert_eq!(elements[0], Term::Nil, "empty rootset must be Nil");
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/1 -- Named scope (one name)
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_named_single_encodes_atom_list() {
    let names = vec![atom("my_server")];
    let env = encode_start_profiling_call(&EprofScope::Named(names));
    assert_eq!(env.label, "eprof:start_profiling/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            // Inner rootset: [my_server]
            match &elements[0] {
                Term::List {
                    elements: inner,
                    tail: inner_tail,
                } => {
                    assert_eq!(inner.len(), 1);
                    assert!(matches!(inner_tail.as_ref(), Term::Nil));
                    assert_eq!(inner[0], atom_term("my_server"));
                }
                other => panic!("expected inner List for rootset, got {other:?}"),
            }
        }
        other => panic!("expected outer List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/1 -- Named scope (multiple names)
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_named_multiple_encodes_atom_list() {
    let names = vec![atom("server_a"), atom("server_b")];
    let env = encode_start_profiling_call(&EprofScope::Named(names));
    match &env.args {
        Term::List { elements, .. } => match &elements[0] {
            Term::List {
                elements: inner,
                tail: inner_tail,
            } => {
                assert_eq!(inner.len(), 2);
                assert!(matches!(inner_tail.as_ref(), Term::Nil));
                assert_eq!(inner[0], atom_term("server_a"));
                assert_eq!(inner[1], atom_term("server_b"));
            }
            other => panic!("expected inner List, got {other:?}"),
        },
        other => panic!("expected outer List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:stop_profiling/0
// ---------------------------------------------------------------------------

#[test]
fn stop_profiling_encodes_eprof_stop_profiling_no_args() {
    let env = encode_stop_profiling_call();
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "stop_profiling");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "eprof:stop_profiling/0");
}

// ---------------------------------------------------------------------------
// eprof:analyze/2
// ---------------------------------------------------------------------------

#[test]
fn analyze_encodes_eprof_analyze_total_empty_opts() {
    let env = encode_analyze_call();
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "analyze");
    assert_eq!(env.label, "eprof:analyze/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], atom_term("total"));
            assert_eq!(elements[1], Term::Nil, "opts must be empty list (Nil)");
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// file:read_file/1
// ---------------------------------------------------------------------------

#[test]
fn read_file_encodes_file_read_file_with_binary_path() {
    let path = b"/tmp/rizer_eprof_live.log";
    let env = encode_read_file_call(path);
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "read_file");
    assert_eq!(env.label, "file:read_file/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Binary(path.to_vec()));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// file:delete/1
// ---------------------------------------------------------------------------

#[test]
fn delete_file_encodes_file_delete_with_binary_path() {
    let path = b"/tmp/rizer_eprof_live.log";
    let env = encode_delete_file_call(path);
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "delete");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], Term::Binary(path.to_vec()));
        }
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

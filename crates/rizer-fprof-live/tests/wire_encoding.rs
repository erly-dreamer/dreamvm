//! Golden ETF argument-encoding tests.
//!
//! Drives the encode_* functions from `_internals` and asserts the
//! resulting `(Module, Function, Args)` triples are exactly what the
//! corresponding BIFs expect.
//!
//! These tests verify the call-to-RPC mapping (the actual value-add of
//! rizer-fprof-live). Wire-format oracle lives in rizer-fprof / rizer-etf.

use rizer_etf::Term;
use rizer_fprof_live::_internals::{
    FprofProcs, encode_profile0_call, encode_profile1_call, encode_sleep_call,
    encode_trace_start_call, encode_trace_stop_call,
};
use rizer_symbols::{Atom, Pid};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

// ---------------------------------------------------------------------------
// trace/1 start form
// ---------------------------------------------------------------------------

/// Helper: extract the options list from a trace_start envelope.
fn trace_start_options(env: &rizer_fprof_live::_internals::RpcEnvelope) -> &Vec<Term> {
    let outer = match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            &elements[0]
        }
        other => panic!("expected outer List, got {other:?}"),
    };
    match outer {
        Term::List { elements, .. } => elements,
        other => panic!("expected options List, got {other:?}"),
    }
}

#[test]
fn trace_start_caller_spawned_encodes_two_options_no_procs() {
    // CallerSpawned omits the {procs, _} option entirely.
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::CallerSpawned);
    assert_eq!(env.module.as_str(), "fprof");
    assert_eq!(env.function.as_str(), "trace");
    assert_eq!(env.label, "fprof:trace/1 start");

    let options = trace_start_options(&env);
    assert_eq!(
        options.len(),
        2,
        "CallerSpawned: options list must have 2 elements (start + file)"
    );
    assert_eq!(options[0], atom_term("start"), "first option is `start`");

    // Second option is {file, Charlist}.
    match &options[1] {
        Term::Tuple(t) => {
            assert_eq!(t.len(), 2);
            assert_eq!(t[0], atom_term("file"), "file tuple key");
            match &t[1] {
                Term::List { elements, tail } => {
                    assert!(matches!(tail.as_ref(), Term::Nil));
                    assert!(!elements.is_empty(), "filename charlist is non-empty");
                    assert_eq!(elements[0], Term::SmallInteger(b'f'), "first char is 'f'");
                }
                other => panic!("expected charlist, got {other:?}"),
            }
        }
        other => panic!("expected file tuple, got {other:?}"),
    }
}

#[test]
fn trace_start_all_encodes_procs_all() {
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::All);
    let options = trace_start_options(&env);
    assert_eq!(
        options.len(),
        3,
        "All: options list must have 3 elements (start + file + procs)"
    );
    // Third element: {procs, all}
    match &options[2] {
        Term::Tuple(t) => {
            assert_eq!(t.len(), 2);
            assert_eq!(t[0], atom_term("procs"), "key is `procs`");
            assert_eq!(t[1], atom_term("all"), "value is `all`");
        }
        other => panic!("expected {{procs, all}} tuple, got {other:?}"),
    }
}

#[test]
fn trace_start_new_encodes_procs_new() {
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::New);
    let options = trace_start_options(&env);
    assert_eq!(options.len(), 3);
    match &options[2] {
        Term::Tuple(t) => {
            assert_eq!(t[0], atom_term("procs"));
            assert_eq!(t[1], atom_term("new"));
        }
        other => panic!("expected {{procs, new}} tuple, got {other:?}"),
    }
}

#[test]
fn trace_start_listed_encodes_procs_pid_list() {
    use rizer_symbols::NodeName;
    let node = NodeName::parse("test@127.0.0.1").unwrap();
    let node_atom = rizer_symbols::Atom::from_utf8(node.as_str().as_bytes()).unwrap();
    let pid = Pid::new(node_atom, 42, 0, 1);
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::Listed(vec![pid.clone()]));
    let options = trace_start_options(&env);
    assert_eq!(options.len(), 3);
    match &options[2] {
        Term::Tuple(t) => {
            assert_eq!(t[0], atom_term("procs"));
            match &t[1] {
                Term::List { elements, tail } => {
                    assert!(matches!(tail.as_ref(), Term::Nil));
                    assert_eq!(elements.len(), 1, "one pid in list");
                    assert_eq!(elements[0], Term::Pid(pid));
                }
                other => panic!("expected pid list, got {other:?}"),
            }
        }
        other => panic!("expected {{procs, [Pid]}} tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// trace/1 stop form
// ---------------------------------------------------------------------------

#[test]
fn trace_stop_encodes_fprof_trace_with_stop_atom() {
    let env = encode_trace_stop_call();
    assert_eq!(env.module.as_str(), "fprof");
    assert_eq!(env.function.as_str(), "trace");
    assert_eq!(env.label, "fprof:trace/1 stop");

    // Args is [stop].
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], atom_term("stop"), "argument is `stop`");
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// profile/0
// ---------------------------------------------------------------------------

#[test]
fn profile0_encodes_fprof_profile_no_args() {
    let env = encode_profile0_call();
    assert_eq!(env.module.as_str(), "fprof");
    assert_eq!(env.function.as_str(), "profile");
    assert_eq!(env.args, Term::Nil, "profile/0 args must be Nil");
    assert_eq!(env.label, "fprof:profile/0");
}

// ---------------------------------------------------------------------------
// profile/1 with {file, Filename}
// ---------------------------------------------------------------------------

#[test]
fn profile1_encodes_fprof_profile_with_file_option() {
    let env = encode_profile1_call("myapp.trace");
    assert_eq!(env.module.as_str(), "fprof");
    assert_eq!(env.function.as_str(), "profile");
    assert_eq!(env.label, "fprof:profile/1");

    // Args is [[{file, Charlist}]].
    let outer = match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            &elements[0]
        }
        other => panic!("expected outer List, got {other:?}"),
    };

    let options = match outer {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1, "one option: {{file, F}}");
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements
        }
        other => panic!("expected options List, got {other:?}"),
    };

    match &options[0] {
        Term::Tuple(t) => {
            assert_eq!(t.len(), 2);
            assert_eq!(t[0], atom_term("file"), "key is `file`");
            match &t[1] {
                Term::List { elements, tail } => {
                    assert!(matches!(tail.as_ref(), Term::Nil));
                    assert!(!elements.is_empty(), "filename charlist is non-empty");
                    assert_eq!(
                        elements[0],
                        Term::SmallInteger(b'm'),
                        "first char of 'myapp.trace'"
                    );
                }
                other => panic!("expected charlist, got {other:?}"),
            }
        }
        other => panic!("expected file tuple, got {other:?}"),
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

// ---------------------------------------------------------------------------
// Charlist encoding: verify multi-char filenames round-trip codepoint-by-codepoint
// ---------------------------------------------------------------------------

#[test]
fn trace_start_filename_chars_match_ascii_codepoints() {
    let filename = "abc.trace";
    let env = encode_trace_start_call(filename, &FprofProcs::CallerSpawned);
    let options = trace_start_options(&env);
    let file_charlist = match &options[1] {
        Term::Tuple(t) => &t[1],
        other => panic!("{other:?}"),
    };
    match file_charlist {
        Term::List { elements, .. } => {
            let bytes: Vec<u8> = elements
                .iter()
                .map(|t| match t {
                    Term::SmallInteger(b) => *b,
                    other => panic!("expected SmallInteger, got {other:?}"),
                })
                .collect();
            assert_eq!(&bytes, filename.as_bytes());
        }
        other => panic!("expected charlist, got {other:?}"),
    }
}

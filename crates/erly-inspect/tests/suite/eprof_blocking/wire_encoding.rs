use erly_etf::Term;
use erly_inspect::eprof::blocking::_internals::{
    encode_analyze_call, encode_analyze_procs_call, encode_delete_file_call,
    encode_eprof_start_call, encode_eprof_stop_call, encode_erlang_processes_call, encode_log_call,
    encode_read_file_call, encode_sleep_call, encode_start_profiling_call,
    encode_start_profiling_pids_call, encode_stop_profiling_call,
};
use erly_inspect::eprof::blocking::EprofPattern;
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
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
fn log_encodes_eprof_log_with_string_path() {
    let path = "/tmp/erly_inspect::eprof::blocking.log";
    let env = encode_log_call(path);
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "log");
    assert_eq!(env.label, "eprof:log/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            match &elements[0] {
                Term::List {
                    elements: chars,
                    tail: char_tail,
                } => {
                    assert!(matches!(char_tail.as_ref(), Term::Nil));
                    let expected: Vec<Term> = path.bytes().map(Term::SmallInteger).collect();
                    assert_eq!(chars, &expected);
                }
                other => panic!("expected string List, got {other:?}"),
            }
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 -- Empty scope, any pattern
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_empty_encodes_empty_rootset_with_pattern() {
    let env = encode_start_profiling_call(&[], &EprofPattern::ANY);
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "start_profiling");
    assert_eq!(env.label, "eprof:start_profiling/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(
                elements.len(),
                2,
                "outer arg list must have two elements (rootset, pattern)"
            );
            assert!(matches!(tail.as_ref(), Term::Nil));
            // First arg: rootset = empty list
            assert_eq!(elements[0], Term::Nil, "empty rootset must be Nil");
            // Second arg: pattern = {'_','_','_'}
            match &elements[1] {
                Term::Tuple(parts) => {
                    assert_eq!(parts.len(), 3);
                    assert_eq!(parts[0], atom_term("_"));
                    assert_eq!(parts[1], atom_term("_"));
                    assert_eq!(parts[2], atom_term("_"));
                }
                other => panic!("expected pattern tuple, got {other:?}"),
            }
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 -- Named scope (one name), any pattern
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_named_single_encodes_atom_list_with_pattern() {
    let names = vec![Atom::known("my_server")];
    let env = encode_start_profiling_call(&names, &EprofPattern::ANY);
    assert_eq!(env.label, "eprof:start_profiling/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            // First arg: rootset = [my_server]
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
            // Second arg: pattern = {'_','_','_'}
            assert!(
                matches!(&elements[1], Term::Tuple(_)),
                "expected pattern tuple"
            );
        }
        other => panic!("expected outer List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 -- Named scope (multiple names), any pattern
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_named_multiple_encodes_atom_list_with_pattern() {
    let names = vec![Atom::known("server_a"), Atom::known("server_b")];
    let env = encode_start_profiling_call(&names, &EprofPattern::ANY);
    match &env.args {
        Term::List { elements, .. } => {
            match &elements[0] {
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
            }
            // Pattern is elements[1].
            assert!(
                matches!(&elements[1], Term::Tuple(_)),
                "expected pattern tuple"
            );
        }
        other => panic!("expected outer List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 -- Pids scope, any pattern
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_pids_encodes_pid_list_with_pattern() {
    let pid = Pid::new(Atom::known("app@127.0.0.1"), 7, 0, 1);
    // PID rootsets are encoded by the pid-list encoder the clients use for
    // `Pids` and the resolved `AllProcesses` expansion.
    let env = encode_start_profiling_pids_call(std::slice::from_ref(&pid), &EprofPattern::ANY);
    match &env.args {
        Term::List { elements, .. } => match &elements[0] {
            Term::List {
                elements: inner,
                tail: inner_tail,
            } => {
                assert!(matches!(inner_tail.as_ref(), Term::Nil));
                assert_eq!(inner, &vec![Term::Pid(pid)]);
            }
            other => panic!("expected pid rootset list, got {other:?}"),
        },
        other => panic!("expected outer List, got {other:?}"),
    }
}

#[test]
fn start_profiling_empty_pids_encodes_nil_rootset() {
    let env = encode_start_profiling_pids_call(&[], &EprofPattern::ANY);
    match &env.args {
        Term::List { elements, .. } => assert!(
            matches!(&elements[0], Term::Nil),
            "empty pid list -> Nil rootset"
        ),
        other => panic!("expected outer List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 -- module-restricted pattern
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_module_pattern_encodes_correct_tuple() {
    let names = vec![Atom::known("rex")];
    let pattern = EprofPattern::module(Atom::known("rex"));
    let env = encode_start_profiling_call(&names, &pattern);
    assert_eq!(env.label, "eprof:start_profiling/2");
    match &env.args {
        Term::List { elements, .. } => match &elements[1] {
            Term::Tuple(parts) => {
                assert_eq!(parts.len(), 3);
                assert_eq!(parts[0], atom_term("rex"), "module must be 'rex'");
                assert_eq!(parts[1], atom_term("_"), "function must be '_'");
                assert_eq!(parts[2], atom_term("_"), "arity must be '_'");
            }
            other => panic!("expected pattern tuple, got {other:?}"),
        },
        other => panic!("expected outer List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2 -- MFA pattern arity boundaries
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_mfa_pattern_arity_zero_encodes_small_integer_zero() {
    // Arity 0 is the minimum valid OTP arity; must encode as SmallInteger(0).
    let pattern = EprofPattern::mfa(Atom::known("mod"), Atom::known("fun"), 0);
    let env = encode_start_profiling_call(&[], &pattern);
    match &env.args {
        Term::List { elements, .. } => match &elements[1] {
            Term::Tuple(parts) => {
                assert_eq!(
                    parts[2],
                    Term::SmallInteger(0),
                    "arity 0 must be SmallInteger(0)"
                );
            }
            other => panic!("expected pattern tuple, got {other:?}"),
        },
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn start_profiling_mfa_pattern_arity_255_encodes_small_integer_255() {
    // 255 is the OTP arity ceiling (erl_vm.h MAX_ARG). With Exact(u8) the
    // type makes values above 255 unrepresentable; this test confirms 255
    // itself encodes as SmallInteger(255), not an Integer or BigInt.
    let pattern = EprofPattern::mfa(Atom::known("mod"), Atom::known("fun"), 255);
    let env = encode_start_profiling_call(&[], &pattern);
    match &env.args {
        Term::List { elements, .. } => match &elements[1] {
            Term::Tuple(parts) => {
                assert_eq!(
                    parts[2],
                    Term::SmallInteger(255),
                    "arity 255 must be SmallInteger(255)"
                );
            }
            other => panic!("expected pattern tuple, got {other:?}"),
        },
        other => panic!("expected List, got {other:?}"),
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
// eprof:analyze/2 -- procs mode
// ---------------------------------------------------------------------------

#[test]
fn analyze_procs_encodes_eprof_analyze_procs_empty_opts() {
    let env = encode_analyze_procs_call();
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "analyze");
    assert_eq!(env.label, "eprof:analyze/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            assert_eq!(elements[0], atom_term("procs"));
            assert_eq!(elements[1], Term::Nil, "opts must be empty list (Nil)");
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// file:read_file/1
// ---------------------------------------------------------------------------

#[test]
fn read_file_encodes_file_read_file_with_charlist_path() {
    // erly-file encodes the path as a charlist (list of codepoint integers),
    // which is the canonical dist-safe form accepted by OTP's file_name/1
    // coercion. The encoder takes &str; the path is ASCII so each
    // element is Term::Integer(byte as i32).
    let path = "/tmp/erly_inspect::eprof::blocking.log";
    let env = encode_read_file_call(path);
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "read_file");
    assert_eq!(env.label, "file:read_file/1");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            // The path argument is itself a charlist (proper list of codepoints).
            let expected: Vec<Term> = path.chars().map(|c| Term::Integer(c as i32)).collect();
            assert_eq!(
                elements[0],
                Term::List {
                    elements: expected,
                    tail: Box::new(Term::Nil),
                }
            );
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// file:delete/1
// ---------------------------------------------------------------------------

#[test]
fn delete_file_encodes_file_delete_with_string_path() {
    let path = "/tmp/erly_inspect::eprof::blocking.log";
    let env = encode_delete_file_call(path);
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "delete");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 1);
            assert!(matches!(tail.as_ref(), Term::Nil));
            // The path travels as a codepoint charlist, not a binary.
            assert!(
                matches!(&elements[0], Term::List { elements, tail }
                    if matches!(tail.as_ref(), Term::Nil)
                        && elements.first() == Some(&Term::SmallInteger(b'/'))),
                "expected a charlist path, got {:?}",
                elements[0]
            );
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn delete_file_path_encoding_matches_log_encoding() {
    // Write (eprof:log/1) and cleanup (file:delete/1) address the same
    // generated filename; both must carry the same codepoint-charlist
    // representation so cleanup cannot target a different native filename
    // than the file the session created when the path has non-ASCII
    // scalars ('é' is one list element, not two UTF-8 bytes).
    let path = "/tmp/erly_eprof_l\u{e9}og.log";
    let delete = encode_delete_file_call(path);
    let log = encode_log_call(path);
    assert_eq!(delete.args, log.args, "delete must encode like log");
    let Term::List { elements, tail } = &delete.args else {
        panic!("expected List args, got {:?}", delete.args);
    };
    assert!(matches!(tail.as_ref(), Term::Nil));
    let expected: Vec<Term> = vec![Term::List {
        elements: path
            .chars()
            .map(|ch| {
                let cp = ch as u32;
                if cp <= u8::MAX as u32 {
                    Term::SmallInteger(cp as u8)
                } else {
                    Term::Integer(cp as i32)
                }
            })
            .collect(),
        tail: Box::new(Term::Nil),
    }];
    assert_eq!(*elements, expected);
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
// erlang:processes/0  (AllProcesses expansion -- step 1)
// ---------------------------------------------------------------------------

#[test]
fn erlang_processes_encodes_no_args_call() {
    // AllProcesses expands to two RPCs: first erlang:processes/0 to
    // fetch the live pid list, then eprof:start_profiling/2 with that list.
    // This test covers the first envelope.
    let env = encode_erlang_processes_call();
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "processes");
    assert_eq!(env.args, Term::Nil, "processes/0 takes no args");
    assert_eq!(env.label, "erlang:processes/0");
}

// ---------------------------------------------------------------------------
// eprof:start_profiling/2  (AllProcesses expansion -- step 2)
// ---------------------------------------------------------------------------

#[test]
fn start_profiling_pids_call_non_empty_encodes_pid_list() {
    // encode_start_profiling_pids_call is the dedicated function used by
    // the AllProcesses expansion after fetching erlang:processes/0.
    // Non-empty pid slice -> proper Erlang list of Term::Pid.
    let pid = Pid::new(Atom::known("app@127.0.0.1"), 12, 0, 1);
    let env = encode_start_profiling_pids_call(std::slice::from_ref(&pid), &EprofPattern::ANY);
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "start_profiling");
    assert_eq!(env.label, "eprof:start_profiling/2");
    match &env.args {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert!(matches!(tail.as_ref(), Term::Nil));
            // First arg: rootset = [pid]
            match &elements[0] {
                Term::List {
                    elements: inner,
                    tail: inner_tail,
                } => {
                    assert!(matches!(inner_tail.as_ref(), Term::Nil));
                    assert_eq!(inner, &vec![Term::Pid(pid)]);
                }
                other => panic!("expected pid rootset list, got {other:?}"),
            }
            // Second arg: pattern = {'_','_','_'}
            match &elements[1] {
                Term::Tuple(parts) => {
                    assert_eq!(parts.len(), 3);
                    assert_eq!(parts[0], atom_term("_"));
                    assert_eq!(parts[1], atom_term("_"));
                    assert_eq!(parts[2], atom_term("_"));
                }
                other => panic!("expected pattern tuple, got {other:?}"),
            }
        }
        other => panic!("expected outer List, got {other:?}"),
    }
}

#[test]
fn start_profiling_pids_call_empty_encodes_nil_rootset() {
    // Empty pid slice from erlang:processes/0 (pathological: no live
    // processes) -> Nil rootset, not a list with zero elements.
    let env = encode_start_profiling_pids_call(&[], &EprofPattern::ANY);
    assert_eq!(env.module.as_str(), "eprof");
    assert_eq!(env.function.as_str(), "start_profiling");
    match &env.args {
        Term::List { elements, .. } => {
            assert!(
                matches!(&elements[0], Term::Nil),
                "empty pid slice must produce Nil rootset"
            );
        }
        other => panic!("expected outer List, got {other:?}"),
    }
}

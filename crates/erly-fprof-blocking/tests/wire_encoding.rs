//! Golden ETF argument-encoding tests.
//!
//! Drives the encode_* functions from `_internals` and asserts the
//! resulting `(Module, Function, Args)` triples are exactly what the
//! corresponding BIFs expect.
//!
//! These tests verify the call-to-RPC mapping (the actual value-add of
//! erly-fprof-blocking). Wire-format oracle lives in erly-fprof / erly-etf.

use erly_etf::Term;
use erly_fprof_blocking::_internals::{
    FprofProcs, encode_profile0_call, encode_profile1_call, encode_sleep_call, encode_start_call,
    encode_stop_call, encode_trace_start_call, encode_trace_stop_call,
};
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

// ---------------------------------------------------------------------------
// trace/1 start form
// ---------------------------------------------------------------------------

/// Helper: extract the options list from a trace_start envelope.
fn trace_start_options(env: &erly_fprof_blocking::_internals::RpcEnvelope) -> &Vec<Term> {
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
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::CallerSpawned, false);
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
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::All, false);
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
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::New, false);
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
    use erly_symbols::NodeName;
    let node = NodeName::parse("test@127.0.0.1").unwrap();
    let node_atom = erly_symbols::Atom::from_utf8(node.as_str().as_bytes()).unwrap();
    let pid = Pid::new(node_atom, 42, 0, 1);
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::Listed(vec![pid.clone()]), false);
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
// trace/1 start form with cpu_time
// ---------------------------------------------------------------------------

/// `cpu_time = true` appends the bare `cpu_time` atom to the options list.
/// fprof's `getopts` accepts the bare atom as an alias for
/// `{cpu_time, true}` (`fprof.erl` lines 897-898, 924-928).
#[test]
fn trace_start_cpu_time_appends_cpu_time_atom() {
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::All, true);
    let options = trace_start_options(&env);
    assert_eq!(
        options.len(),
        4,
        "All + cpu_time: options must be start + file + procs + cpu_time"
    );
    assert_eq!(
        options[3],
        atom_term("cpu_time"),
        "last option is the bare `cpu_time` atom"
    );
}

/// With `CallerSpawned` (no procs option) `cpu_time = true` still appends
/// `cpu_time` right after the file tuple.
#[test]
fn trace_start_cpu_time_caller_spawned_appends_cpu_time() {
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::CallerSpawned, true);
    let options = trace_start_options(&env);
    assert_eq!(
        options.len(),
        3,
        "CallerSpawned + cpu_time: options must be start + file + cpu_time"
    );
    assert_eq!(options[2], atom_term("cpu_time"), "cpu_time atom is last");
}

/// `cpu_time = false` (the default) emits no `cpu_time` option, so the
/// options list is unchanged from the wallclock encoding.
#[test]
fn trace_start_no_cpu_time_omits_cpu_time_atom() {
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::All, false);
    let options = trace_start_options(&env);
    assert_eq!(options.len(), 3, "no cpu_time atom when cpu_time = false");
    assert!(
        !options.iter().any(|o| *o == atom_term("cpu_time")),
        "cpu_time atom must be absent"
    );
}

// ---------------------------------------------------------------------------
// start/0 and stop/0
// ---------------------------------------------------------------------------

/// `fprof:start()` encodes as module `fprof`, function `start`, no args.
#[test]
fn start_encodes_fprof_start_no_args() {
    let env = encode_start_call();
    assert_eq!(env.module.as_str(), "fprof");
    assert_eq!(env.function.as_str(), "start");
    assert_eq!(env.args, Term::Nil, "start/0 args must be Nil");
    assert_eq!(env.label, "fprof:start/0");
}

/// `fprof:stop()` encodes as module `fprof`, function `stop`, no args.
#[test]
fn stop_encodes_fprof_stop_no_args() {
    let env = encode_stop_call();
    assert_eq!(env.module.as_str(), "fprof");
    assert_eq!(env.function.as_str(), "stop");
    assert_eq!(env.args, Term::Nil, "stop/0 args must be Nil");
    assert_eq!(env.label, "fprof:stop/0");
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
    let env = encode_trace_start_call(filename, &FprofProcs::CallerSpawned, false);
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

/// OTP's file driver interprets integer-list filenames as Unicode codepoints,
/// not as UTF-8 byte sequences.  A non-ASCII filename like "café.log" has
/// 'é' at codepoint U+00E9 (233).  When encoded as UTF-8 that is the two-byte
/// sequence [0xC3, 0xA9]; encoded as a codepoint charlist it is the single
/// integer [233].  OTP interprets the list as Unicode so we must emit codepoints
/// (one SmallInteger or Integer per character) rather than UTF-8 bytes.
///
/// This test must fail before the fix (the buggy code flat_maps UTF-8 bytes,
/// producing [0xC3, 0xA9, ...] for 'é' rather than [233, ...]).
#[test]
fn trace_start_non_ascii_filename_encodes_codepoints_not_utf8_bytes() {
    // 'é' = U+00E9 = 233 decimal.  Its UTF-8 encoding is [0xC3 = 195, 0xA9 = 169].
    // The correct charlist is [SmallInteger(99), SmallInteger(97), SmallInteger(102), SmallInteger(233), ...].
    let filename = "café.log";
    let env = encode_trace_start_call(filename, &FprofProcs::CallerSpawned, false);
    let options = trace_start_options(&env);
    let file_charlist = match &options[1] {
        Term::Tuple(t) => &t[1],
        other => panic!("{other:?}"),
    };
    let elements = match file_charlist {
        Term::List { elements, tail } => {
            assert!(matches!(tail.as_ref(), Term::Nil));
            elements
        }
        other => panic!("expected charlist, got {other:?}"),
    };

    // "café.log" has 8 characters (c, a, f, é, ., l, o, g).
    assert_eq!(
        elements.len(),
        8,
        "charlist must have one element per Unicode codepoint, not per UTF-8 byte"
    );

    // Collect the integer values: accept both SmallInteger and Integer variants.
    let codepoints: Vec<u32> = elements
        .iter()
        .map(|t| match t {
            Term::SmallInteger(b) => *b as u32,
            Term::Integer(i) => *i as u32,
            other => panic!("expected integer term for codepoint, got {other:?}"),
        })
        .collect();

    // Verify key codepoints: 'c'=99, 'a'=97, 'f'=102, 'é'=233, '.'=46, 'l'=108, 'o'=111, 'g'=103.
    let expected: Vec<u32> = "café.log".chars().map(|c| c as u32).collect();
    assert_eq!(
        codepoints, expected,
        "charlist must contain Unicode codepoints, got {codepoints:?}, expected {expected:?}"
    );
}

// ---------------------------------------------------------------------------
// FprofProcs::Existing encodes {procs, existing}
// ---------------------------------------------------------------------------

/// `FprofProcs::Existing` maps to `{procs, existing}`.
///
/// Covers the `Existing` arm of `encode_procs_option`, which was previously
/// untested (only `All` and `New` had direct wire tests).
#[test]
fn trace_start_existing_encodes_procs_existing() {
    let env = encode_trace_start_call("fprof.trace", &FprofProcs::Existing, false);
    let options = trace_start_options(&env);
    assert_eq!(
        options.len(),
        3,
        "Existing: options list must have 3 elements (start + file + procs)"
    );
    match &options[2] {
        Term::Tuple(t) => {
            assert_eq!(t.len(), 2);
            assert_eq!(t[0], atom_term("procs"), "key is `procs`");
            assert_eq!(t[1], atom_term("existing"), "value is `existing`");
        }
        other => panic!("expected {{procs, existing}} tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// encode_sleep_call: BigInt arm coverage for u64 > i32::MAX
// ---------------------------------------------------------------------------

/// `encode_sleep_call` uses `Term::BigInt` for values above `i32::MAX`
/// (approximately 25 days in milliseconds).  Covers the BigInt arm of
/// `u64_ms_term`, which was previously unreachable from the existing tests.
#[test]
fn sleep_above_i32_max_encodes_bigint() {
    let ms: u64 = (i32::MAX as u64) + 1; // 2147483648
    let env = encode_sleep_call(ms);
    match &env.args {
        Term::List { elements, .. } => match &elements[0] {
            Term::BigInt(bi) => {
                // Verify the value round-trips: reconstruct the u64 from little-endian digits.
                let reconstructed: u64 = bi
                    .digits
                    .iter()
                    .enumerate()
                    .map(|(i, &b)| (b as u64) << (8 * i))
                    .sum();
                assert_eq!(
                    reconstructed, ms,
                    "BigInt digits must encode the original ms value"
                );
                assert_eq!(bi.sign, erly_etf::Sign::Positive);
            }
            other => panic!("expected Term::BigInt for ms > i32::MAX, got {other:?}"),
        },
        other => panic!("expected List, got {other:?}"),
    }
}

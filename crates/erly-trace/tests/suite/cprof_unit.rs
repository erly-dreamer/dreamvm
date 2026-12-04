//! Unit tests for `erly_trace::cprof::parse_term`.
//!
//! Per-error-variant coverage using hand-built [`erly_etf::Term`] values.
//! Covers: 2-tuple form, 3-tuple form, empty module list, single-function
//! per module, BigInt counts, negative count rejection, improper list
//! rejection, wrong MFA shape, wrong top-level shape.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Mfa};

use erly_trace::cprof::{CprofAnalysis, CprofError, CprofFunction, CprofModule, parse_term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn small(n: u8) -> Term {
    Term::SmallInteger(n)
}

fn integer(n: i32) -> Term {
    Term::Integer(n)
}

fn nil() -> Term {
    Term::Nil
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn improper_list(elements: Vec<Term>, tail: Term) -> Term {
    Term::List {
        elements,
        tail: Box::new(tail),
    }
}

fn tuple(elements: Vec<Term>) -> Term {
    Term::Tuple(elements)
}

fn mfa_tuple(m: &str, f: &str, a: u8) -> Term {
    tuple(vec![atom(m), atom(f), small(a)])
}

fn func_entry(m: &str, f: &str, a: u8, count: u8) -> Term {
    tuple(vec![mfa_tuple(m, f, a), small(count)])
}

fn mod_entry(m: &str, mod_count: u8, funcs: Vec<Term>) -> Term {
    tuple(vec![atom(m), small(mod_count), list(funcs)])
}

fn analyse_01(total: u8, modules: Vec<Term>) -> Term {
    tuple(vec![small(total), list(modules)])
}

// ---------------------------------------------------------------------------
// Aggregate 2-tuple form: happy path
// ---------------------------------------------------------------------------

#[test]
fn analyse_01_empty_module_list() {
    let term = analyse_01(0, vec![]);
    let analysis = parse_term(term).unwrap();
    assert_eq!(analysis.total_call_count(), 0);
    assert!(analysis.modules().is_empty());
}

#[test]
fn analyse_01_single_module_single_function() {
    let funcs = vec![func_entry("mymod", "do_it", 1, 42)];
    let mods = vec![mod_entry("mymod", 42, funcs)];
    let term = analyse_01(42, mods);
    let analysis = parse_term(term).unwrap();

    assert_eq!(analysis.total_call_count(), 42);
    assert_eq!(analysis.modules().len(), 1);

    let m = &analysis.modules()[0];
    assert_eq!(m.module.as_str(), "mymod");
    assert_eq!(m.mod_call_count, 42);
    assert_eq!(m.functions.len(), 1);

    let f = &m.functions[0];
    assert_eq!(f.mfa.module.as_str(), "mymod");
    assert_eq!(f.mfa.function.as_str(), "do_it");
    assert_eq!(f.mfa.arity, 1);
    assert_eq!(f.call_count, 42);
}

#[test]
fn analyse_01_multiple_modules() {
    let mods = vec![
        mod_entry("lists", 100, vec![func_entry("lists", "foldl", 3, 100)]),
        mod_entry("mymod", 5, vec![func_entry("mymod", "go", 0, 5)]),
    ];
    let term = analyse_01(105, mods);
    let analysis = parse_term(term).unwrap();

    assert_eq!(analysis.total_call_count(), 105);
    assert_eq!(analysis.modules().len(), 2);
    assert_eq!(analysis.modules()[0].module.as_str(), "lists");
    assert_eq!(analysis.modules()[1].module.as_str(), "mymod");
}

// ---------------------------------------------------------------------------
// Single-module 3-tuple form: happy path
// ---------------------------------------------------------------------------

#[test]
fn analyse_2_single_module() {
    let funcs = vec![func_entry("worker", "sum_to", 1, 10)];
    let term = tuple(vec![atom("worker"), small(10), list(funcs)]);
    let analysis = parse_term(term).unwrap();

    // Lifts to a single-module CprofAnalysis; total_call_count == mod_call_count.
    assert_eq!(analysis.total_call_count(), 10);
    assert_eq!(analysis.modules().len(), 1);
    let m = &analysis.modules()[0];
    assert_eq!(m.module.as_str(), "worker");
    assert_eq!(m.mod_call_count, 10);
    // The supplied function row is lifted verbatim.
    assert_eq!(m.functions.len(), 1);
    let f = &m.functions[0];
    assert_eq!(f.mfa.module.as_str(), "worker");
    assert_eq!(f.mfa.function.as_str(), "sum_to");
    assert_eq!(f.mfa.arity, 1);
    assert_eq!(f.call_count, 10);
}

#[test]
fn analyse_2_empty_func_list() {
    let term = tuple(vec![atom("idle"), small(0), nil()]);
    let analysis = parse_term(term).unwrap();
    assert_eq!(analysis.total_call_count(), 0);
    assert_eq!(analysis.modules()[0].functions.len(), 0);
}

// ---------------------------------------------------------------------------
// BigInt counts
// ---------------------------------------------------------------------------

fn bigint_u64(n: u64) -> Term {
    // Encode n as little-endian base-256 digits.
    let mut digits = Vec::new();
    let mut v = n;
    while v > 0 {
        digits.push((v & 0xff) as u8);
        v >>= 8;
    }
    if digits.is_empty() {
        digits.push(0);
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

#[test]
fn bigint_count_accepted() {
    // Use a count > u32::MAX to exercise the BigInt path. OTP computes the
    // aggregate from the published module counts (cprof.erl:332-336), so
    // the synthetic reply carries a module row whose count equals the total.
    let large: u64 = u32::MAX as u64 + 1;
    let term = tuple(vec![
        bigint_u64(large),
        list(vec![tuple(vec![atom("mymod"), bigint_u64(large), nil()])]),
    ]);
    let analysis = parse_term(term).unwrap();
    assert_eq!(analysis.total_call_count(), large);
}

#[test]
fn bigint_zero_accepted() {
    let term = tuple(vec![
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0],
        }),
        nil(),
    ]);
    let analysis = parse_term(term).unwrap();
    assert_eq!(analysis.total_call_count(), 0);
}

#[test]
fn bigint_too_large_rejected() {
    // 9 bytes -> overflows u64.
    let term = tuple(vec![
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1], // 9 digits
        }),
        nil(),
    ]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            CprofError::InvalidCount {
                field: "total_call_count",
                ..
            }
        ),
        "expected InvalidCount for total_call_count, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Negative count rejection
// ---------------------------------------------------------------------------

#[test]
fn negative_integer_count_rejected() {
    let term = tuple(vec![integer(-1), nil()]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            CprofError::InvalidCount {
                field: "total_call_count",
                ..
            }
        ),
        "expected InvalidCount, got {err:?}"
    );
}

#[test]
fn negative_bigint_count_rejected() {
    let term = tuple(vec![
        Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![1],
        }),
        nil(),
    ]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            CprofError::InvalidCount {
                field: "total_call_count",
                ..
            }
        ),
        "expected InvalidCount, got {err:?}"
    );
}

#[test]
fn negative_mod_count_rejected() {
    let bad_mod = tuple(vec![atom("mymod"), integer(-5), nil()]);
    let term = tuple(vec![small(0), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            CprofError::InvalidCount {
                field: "mod_call_count",
                ..
            }
        ),
        "expected InvalidCount for mod_call_count, got {err:?}"
    );
}

#[test]
fn negative_func_count_rejected() {
    let bad_func = tuple(vec![mfa_tuple("m", "f", 0), integer(-1)]);
    let bad_mod = tuple(vec![atom("m"), small(1), list(vec![bad_func])]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            CprofError::InvalidCount {
                field: "func_call_count",
                ..
            }
        ),
        "expected InvalidCount for func_call_count, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Improper list rejection
// ---------------------------------------------------------------------------

#[test]
fn improper_module_list_rejected() {
    // Tail is an atom instead of Nil.
    let term = tuple(vec![small(0), improper_list(vec![], atom("tail"))]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for improper list, got {err:?}"
    );
}

#[test]
fn improper_func_list_rejected() {
    let bad_mod = tuple(vec![
        atom("m"),
        small(1),
        improper_list(vec![func_entry("m", "f", 0, 1)], small(99)),
    ]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for improper func list, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Wrong top-level shape
// ---------------------------------------------------------------------------

#[test]
fn top_level_not_tuple_rejected() {
    let err = parse_term(atom("not_a_tuple")).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape, got {err:?}"
    );
}

#[test]
fn top_level_1_tuple_rejected() {
    let err = parse_term(tuple(vec![small(0)])).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for 1-tuple, got {err:?}"
    );
}

#[test]
fn top_level_4_tuple_rejected() {
    let err = parse_term(tuple(vec![small(0), nil(), small(0), small(0)])).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for 4-tuple, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Wrong MFA shape
// ---------------------------------------------------------------------------

#[test]
fn mfa_not_tuple_rejected() {
    let bad_func = tuple(vec![atom("not_an_mfa_tuple"), small(1)]);
    let bad_mod = tuple(vec![atom("m"), small(1), list(vec![bad_func])]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidMfa { .. }),
        "expected InvalidMfa, got {err:?}"
    );
}

#[test]
fn mfa_wrong_arity_tuple_rejected() {
    // 2-tuple MFA instead of 3-tuple.
    let bad_mfa = tuple(vec![atom("m"), atom("f")]);
    let bad_func = tuple(vec![bad_mfa, small(1)]);
    let bad_mod = tuple(vec![atom("m"), small(1), list(vec![bad_func])]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidMfa { .. }),
        "expected InvalidMfa, got {err:?}"
    );
}

#[test]
fn mfa_arity_not_integer_rejected() {
    let bad_mfa = tuple(vec![atom("m"), atom("f"), atom("bad_arity")]);
    let bad_func = tuple(vec![bad_mfa, small(1)]);
    let bad_mod = tuple(vec![atom("m"), small(1), list(vec![bad_func])]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidMfa { .. }),
        "expected InvalidMfa for non-integer arity, got {err:?}"
    );
}

#[test]
fn mfa_arity_bigint_overflow_u32_rejected() {
    // BigInt arity with value > u32::MAX must fail InvalidMfa rather than
    // silently truncate via `as u32`. Build a 5-byte BigInt magnitude
    // (2^32, just past the u32 boundary).
    let big_arity = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 1],
    });
    let bad_mfa = tuple(vec![atom("m"), atom("f"), big_arity]);
    let bad_func = tuple(vec![bad_mfa, small(1)]);
    let bad_mod = tuple(vec![atom("m"), small(1), list(vec![bad_func])]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidMfa { ref detail } if detail.contains("overflows u32")),
        "expected InvalidMfa(arity overflows u32), got {err:?}"
    );
}

#[test]
fn mfa_module_not_atom_rejected() {
    let bad_mfa = tuple(vec![small(99), atom("f"), small(0)]);
    let bad_func = tuple(vec![bad_mfa, small(1)]);
    let bad_mod = tuple(vec![atom("m"), small(1), list(vec![bad_func])]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidMfa { .. }),
        "expected InvalidMfa for non-atom module, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Integer(i32) non-negative accepted
// ---------------------------------------------------------------------------

#[test]
fn integer_i32_non_negative_accepted() {
    // OTP computes the aggregate from the published module counts
    // (cprof.erl:332-336), so the synthetic reply carries a module row
    // whose count equals the total.
    let term = tuple(vec![
        integer(1000),
        list(vec![tuple(vec![atom("mymod"), integer(1000), nil()])]),
    ]);
    let analysis = parse_term(term).unwrap();
    assert_eq!(analysis.total_call_count(), 1000);
}

// ---------------------------------------------------------------------------
// Module entry wrong shape
// ---------------------------------------------------------------------------

#[test]
fn module_entry_wrong_tuple_arity_rejected() {
    // 2-tuple module entry instead of 3-tuple.
    let bad_mod = tuple(vec![atom("m"), small(1)]);
    let term = tuple(vec![small(1), list(vec![bad_mod])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for wrong module-entry arity, got {err:?}"
    );
}

#[test]
fn module_entry_not_tuple_rejected() {
    let term = tuple(vec![small(1), list(vec![atom("just_an_atom")])]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for non-tuple module entry, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// CprofModule::hidden_call_count
// ---------------------------------------------------------------------------

fn make_module(module: &str, mod_call_count: u64, funcs: &[(&str, &str, u32, u64)]) -> CprofModule {
    let functions = funcs
        .iter()
        .map(|(m, f, a, c)| CprofFunction {
            mfa: Mfa {
                module: Atom::known(m),
                function: Atom::known(f),
                arity: *a,
            },
            call_count: *c,
        })
        .collect();
    CprofModule {
        module: Atom::known(module),
        mod_call_count,
        functions,
    }
}

#[test]
fn hidden_call_count_with_filtered_functions() {
    // mod_call_count 1000, functions sum to 700 -> hidden = 300.
    let m = make_module(
        "mymod",
        1000,
        &[("mymod", "foo", 0, 400), ("mymod", "bar", 1, 300)],
    );
    assert_eq!(m.hidden_call_count(), 300);
}

#[test]
fn hidden_call_count_all_visible_is_zero() {
    // mod_call_count == sum(functions) -> no filtering -> hidden = 0.
    let m = make_module(
        "mymod",
        500,
        &[("mymod", "foo", 0, 300), ("mymod", "bar", 1, 200)],
    );
    assert_eq!(m.hidden_call_count(), 0);
}

#[test]
fn hidden_call_count_empty_functions_is_mod_count() {
    // Empty function list (Limit filtered everything) -> hidden = mod_call_count.
    let m = make_module("mymod", 42, &[]);
    assert_eq!(m.hidden_call_count(), 42);
}

#[test]
fn hidden_call_count_saturates_on_fabricated_data() {
    // Fabricated data where sum(functions) > mod_call_count -> saturate to 0.
    let m = make_module("mymod", 10, &[("mymod", "foo", 0, 20)]);
    assert_eq!(m.hidden_call_count(), 0);
}

#[test]
fn hidden_call_count_zero_mod_count() {
    let m = make_module("mymod", 0, &[]);
    assert_eq!(m.hidden_call_count(), 0);
}

// ---------------------------------------------------------------------------
// CprofAnalysis::new -- programmatic constructor for simulators / harnesses
// ---------------------------------------------------------------------------

#[test]
fn analysis_new_round_trips_fields_through_accessors() {
    // The doc on `CprofAnalysis::new` calls it out as the entry point for
    // downstream simulators and test harnesses; pin that contract with a
    // round-trip test asserting the accessors surface the constructor
    // input, including the nested per-module totals and function rows.
    let modules = vec![
        make_module("a_mod", 5, &[("a_mod", "foo", 0, 3)]),
        make_module("b_mod", 7, &[("b_mod", "bar", 1, 7)]),
    ];
    let analysis = CprofAnalysis::new(42, modules.clone());
    assert_eq!(analysis.total_call_count(), 42);

    let out = analysis.modules();
    assert_eq!(out.len(), modules.len());
    for (expected, actual) in modules.iter().zip(out) {
        assert_eq!(actual.module, expected.module);
        assert_eq!(actual.mod_call_count, expected.mod_call_count);
        assert_eq!(actual.functions, expected.functions);
    }
}

#[test]
fn analysis_new_with_empty_modules_is_legal() {
    let analysis = CprofAnalysis::new(0, vec![]);
    assert_eq!(analysis.total_call_count(), 0);
    assert!(analysis.modules().is_empty());
}

// ---------------------------------------------------------------------------
// Decoder-side consistency: OTP cprof.erl invariants (cprof.erl:332-336,
// 373-383) are checked once at the boundary, so the model can trust them.
// ---------------------------------------------------------------------------

#[test]
fn aggregate_total_mismatch_is_rejected() {
    // OTP computes AllCallCount by summing the published module counts, so
    // a total that contradicts the rows is not stock output.
    let mods = vec![
        mod_entry("lists", 100, vec![func_entry("lists", "foldl", 3, 100)]),
        mod_entry("mymod", 5, vec![func_entry("mymod", "go", 0, 5)]),
    ];
    let term = analyse_01(200, mods);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for contradictory aggregate total, got {err:?}"
    );
}

#[test]
fn cross_module_function_row_is_rejected() {
    // OTP builds every MFA from the enclosing module atom, so a function
    // row attributed to a different module is not stock output.
    let funcs = vec![func_entry("other_mod", "do_it", 1, 42)];
    let term = analyse_01(42, vec![mod_entry("mymod", 42, funcs)]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for cross-module function row, got {err:?}"
    );
}

#[test]
fn cross_module_function_row_rejected_in_single_module_form() {
    let funcs = vec![func_entry("other_mod", "do_it", 1, 42)];
    let term = tuple(vec![atom("mymod"), small(42), list(funcs)]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for cross-module function row, got {err:?}"
    );
}

#[test]
fn module_count_below_visible_sum_is_rejected() {
    // OTP's ModCallCount covers every function in the module (including
    // Limit-filtered ones), so it can never be below the retained sum.
    let funcs = vec![func_entry("mymod", "do_it", 1, 20)];
    let term = analyse_01(20, vec![mod_entry("mymod", 10, funcs)]);
    let err = parse_term(term).unwrap_err();
    assert!(
        matches!(err, CprofError::InvalidShape { .. }),
        "expected InvalidShape for mod_call_count below the visible sum, got {err:?}"
    );
}

#[test]
fn module_count_above_visible_sum_is_accepted() {
    // Limit filtering legitimately hides functions from the retained list
    // while their counts stay inside ModCallCount (cprof.erl doc).
    let funcs = vec![func_entry("mymod", "kept", 0, 20)];
    let term = analyse_01(30, vec![mod_entry("mymod", 30, funcs)]);
    let analysis = parse_term(term).unwrap();
    assert_eq!(analysis.modules()[0].hidden_call_count(), 10);
}

// ---------------------------------------------------------------------------
// hidden_call_count: width-safe accumulation
// ---------------------------------------------------------------------------

#[test]
fn hidden_call_count_sums_without_overflow_panic() {
    // Two individually representable counts whose sum exceeds u64::MAX
    // must saturate instead of panicking (or wrapping in release).
    let big = u64::MAX;
    let m = CprofModule {
        module: Atom::from_utf8(b"mymod".as_slice()).unwrap(),
        mod_call_count: big,
        functions: vec![
            CprofFunction {
                mfa: Mfa {
                    module: Atom::from_utf8(b"mymod".as_slice()).unwrap(),
                    function: Atom::from_utf8(b"foo".as_slice()).unwrap(),
                    arity: 0,
                },
                call_count: big,
            },
            CprofFunction {
                mfa: Mfa {
                    module: Atom::from_utf8(b"mymod".as_slice()).unwrap(),
                    function: Atom::from_utf8(b"bar".as_slice()).unwrap(),
                    arity: 1,
                },
                call_count: big,
            },
        ],
    };
    // The visible sum saturates at u64::MAX, so hidden saturates to 0.
    assert_eq!(m.hidden_call_count(), 0);
}

// ---------------------------------------------------------------------------
// Error source traversal
// ---------------------------------------------------------------------------

#[test]
fn etf_error_exposes_its_source() {
    // CprofError::Etf annotates the wrapped DecodeError with
    // #[source], so standard error-source traversal (anyhow, error
    // chains, reports) reaches the underlying decode failure.
    let bad = erly_etf::decode_with_prefix(b"\x00")
        .expect_err("a lone zero byte is not a valid ETF term");
    let err = CprofError::Etf(bad);
    let source = std::error::Error::source(&err)
        .expect("Etf must expose its wrapped DecodeError as the source");
    assert!(
        source.is::<erly_etf::DecodeError>(),
        "source should be the DecodeError, got {source:?}"
    );
}

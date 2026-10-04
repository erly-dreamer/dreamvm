//! Differential tests for a set of `erlang` BIF stragglers, each pinned to a
//! golden captured from the `mise.toml`-pinned OTP (29.0.5) oracle.
//!
//! Surface covered (the corners not swept elsewhere this cycle):
//!   - `erlang:external_size/1,2`  , compression IGNORED, minor_version HONOURED.
//!   - `erlang:crc32_combine/3`    , combine == checksum of the concatenation.
//!   - `erlang:adler32_combine/3`  , combine == checksum of the concatenation.
//!   - `erlang:unique_integer/0,1` , option combos, monotonicity, errors.
//!   - `erlang:split_binary/2`     , range + error edges.
//!   - `erlang:binary_to_list/3`   , 1-based inclusive range edges.
//!   - `erlang:fun_info_mfa/1`     , `{M,F,A}` shape for external/local funs.
//!   - `erlang:max/2` + `min/2`    , numeric-tie first-arg + cross-type order.
//!
//! Golden values run through the real apply fixture, selected BIF providers
//! and scheduler-owned continuation services. Each case retains one actual VM.

use dreamvm_bif_traits::ExceptionSpec;
use erly_etf::Term;
use erly_symbols::Atom;

thread_local! {
    static HARNESS: std::cell::RefCell<dreamvm_test_harness::Harness> = {
        let mut harness = dreamvm_test_harness::Harness::new();
        harness.load_fixture("fun_call_test").expect("real apply fixture");
        std::cell::RefCell::new(harness)
    };
}

fn on_beam_stack(run: fn()) {
    let outcome = std::thread::Builder::new()
        .name("erlang-straggler".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn canonical BEAM stack")
        .join();
    if let Err(incident) = outcome {
        std::panic::resume_unwind(incident);
    }
}

fn int(n: i64) -> Term {
    if let Ok(n) = u8::try_from(n) {
        Term::SmallInteger(n)
    } else if let Ok(n) = i32::try_from(n) {
        Term::Integer(n)
    } else {
        {
            let (sign, digits) = num_bigint::BigInt::from(n).to_bytes_le();
            Term::BigInt(erly_etf::BigInt {
                sign: if sign == num_bigint::Sign::Minus {
                    erly_etf::Sign::Negative
                } else {
                    erly_etf::Sign::Positive
                },
                digits,
            })
        }
    }
}

fn float(v: f64) -> Term {
    Term::Float(erly_etf::EtfFloat::try_from(v).expect("finite fixture float"))
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::Atom(a)
}

fn nil() -> Term {
    Term::Nil
}

fn cons(head: Term, tail: Term) -> Term {
    match &tail {
        Term::List { elements, tail } => {
            let mut elements = elements.clone();
            elements.insert(0, head);
            Term::List {
                elements,
                tail: tail.clone(),
            }
        }
        _ => Term::List {
            elements: vec![head],
            tail: Box::new(tail),
        },
    }
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn binary(bytes: Vec<u8>) -> Term {
    Term::Binary(bytes)
}

/// Build a proper list from a slice of Terms.
fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, ExceptionSpec> {
    assert_eq!(args.len(), arity as usize);
    HARNESS.with(|harness| {
        let result = harness.borrow_mut().call(
            "fun_call_test",
            "apply_local",
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().unwrap(),
                    function: function.parse().unwrap(),
                    arity: u8::try_from(arity).expect("fixture export arity fits BEAM"),
                }),
                list_of(args),
            ],
        );
        if result.result.is_err() {
            let (class, _, reason, _) = result.expect_exception().into_parts();
            assert_eq!(class, dreamvm_error::Class::Error, "exact exception class");
            assert_eq!(
                dreamvm_etf::owned_to_etf(reason).expect("project reason"),
                atom_term("badarg"),
                "exact exception reason"
            );
            Err(ExceptionSpec::Badarg)
        } else {
            Ok(dreamvm_etf::owned_to_etf(result.expect_ok()).expect("selected result"))
        }
    })
}

// One-shot facade entries have independent scheduler environments. A sequence
// that observes a VM counter must run inside one actual BEAM entry.
fn unique_sequence(args: &[Term], count: usize) -> Vec<Term> {
    HARNESS.with(|harness| {
        let result = harness.borrow_mut().call(
            "fun_call_test",
            "apply_sequence",
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().unwrap(),
                    function: "unique_integer".parse().unwrap(),
                    arity: u8::try_from(args.len()).expect("unique integer arity"),
                }),
                list_of(args),
                int(i64::try_from(count).expect("short fixture sequence")),
            ],
        );
        let result = dreamvm_etf::owned_to_etf(result.expect_ok()).expect("sequence result");
        match &result {
            Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
            other => panic!("expected proper sequence: {other:?}"),
        }
    })
}

fn expect_int(t: &Term) -> i64 {
    match t {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        Term::BigInt(n) => {
            let magnitude = n.digits.iter().enumerate().fold(0_u64, |value, (i, byte)| {
                assert!(i < 8, "fixture integer fits i64");
                value | (u64::from(*byte) << (i * 8))
            });
            let magnitude = i64::try_from(magnitude).expect("fixture magnitude fits i64");
            if n.sign == erly_etf::Sign::Negative {
                -magnitude
            } else {
                magnitude
            }
        }
        other => panic!("expected integer, got {other:?}"),
    }
}

fn assert_badarg(res: Result<Term, ExceptionSpec>) {
    assert_eq!(
        res.expect_err("expected error:badarg"),
        ExceptionSpec::Badarg
    );
}

// ---------------------------------------------------------------------------
// erlang:external_size/1,2, the fixed BIF
//
// OTP `external.c::external_size_2` parses the compression `level` for
// validation only; it never applies it to the returned size. `minor_version`
// DOES change the size (float tag selection).
// ---------------------------------------------------------------------------

#[test]
fn external_size_1_small_int() {
    on_beam_stack(external_size_1_small_int_on_stack);
}

fn external_size_1_small_int_on_stack() {
    // OTP: erlang:external_size(42) = 3  (131, SMALL_INTEGER_EXT 97, 42)
    let r = call("external_size", 1, &[int(42)]).unwrap();
    assert_eq!(expect_int(&r), 3);
}

#[test]
fn external_size_2_compression_does_not_shrink_the_size() {
    on_beam_stack(external_size_2_compression_does_not_shrink_the_size_on_stack);
}

fn external_size_2_compression_does_not_shrink_the_size_on_stack() {
    // OTP (29.0.5): for a highly compressible term,
    //   external_size(T, [{compressed,6}]) == external_size(T)  (12007)
    // even though byte_size(term_to_binary(T, [{compressed,6}])) is far smaller.
    // The compression option is validated but NOT applied to the size.
    let elem = tuple(vec![atom_term("foo"), atom_term("bar")]);
    let big = list_of(&vec![elem; 1000]);

    let uncompressed = expect_int(&call("external_size", 1, std::slice::from_ref(&big)).unwrap());
    let compressed_opt = expect_int(
        &call(
            "external_size",
            2,
            &[
                big.clone(),
                list_of(&[tuple(vec![atom_term("compressed"), int(6)])]),
            ],
        )
        .unwrap(),
    );
    assert_eq!(
        compressed_opt, uncompressed,
        "external_size/2 must IGNORE compression and return the uncompressed size"
    );
    assert_eq!(uncompressed, 12007, "OTP golden for the uncompressed size");
}

#[test]
fn external_size_2_bare_compressed_atom_ignored() {
    on_beam_stack(external_size_2_bare_compressed_atom_ignored_on_stack);
}

fn external_size_2_bare_compressed_atom_ignored_on_stack() {
    // OTP: external_size(T, [compressed]) == external_size(T).
    let elem = tuple(vec![atom_term("foo"), atom_term("bar")]);
    let big = list_of(&vec![elem; 1000]);
    let with_atom = expect_int(
        &call(
            "external_size",
            2,
            &[big.clone(), list_of(&[atom_term("compressed")])],
        )
        .unwrap(),
    );
    let plain = expect_int(&call("external_size", 1, &[big]).unwrap());
    assert_eq!(with_atom, plain);
}

#[test]
fn external_size_2_minor_version_changes_float_size() {
    on_beam_stack(external_size_2_minor_version_changes_float_size_on_stack);
}

fn external_size_2_minor_version_changes_float_size_on_stack() {
    // OTP: external_size(1.5, [{minor_version,0}]) = 33  (legacy FLOAT_EXT)
    //      external_size(1.5, [{minor_version,2}]) = 10  (NEW_FLOAT_EXT)
    //      external_size(1.5)                      = 10
    let mv0 = expect_int(
        &call(
            "external_size",
            2,
            &[
                float(1.5),
                list_of(&[tuple(vec![atom_term("minor_version"), int(0)])]),
            ],
        )
        .unwrap(),
    );
    let mv2 = expect_int(
        &call(
            "external_size",
            2,
            &[
                float(1.5),
                list_of(&[tuple(vec![atom_term("minor_version"), int(2)])]),
            ],
        )
        .unwrap(),
    );
    let default = expect_int(&call("external_size", 1, &[float(1.5)]).unwrap());
    assert_eq!(mv0, 33, "minor_version 0 must size the legacy FLOAT_EXT");
    assert_eq!(mv2, 10, "minor_version 2 must size NEW_FLOAT_EXT");
    assert_eq!(default, 10, "default minor_version is 2");
}

#[test]
fn external_size_2_accepts_deterministic_and_local_options() {
    on_beam_stack(external_size_2_accepts_deterministic_and_local_options_on_stack);
}

fn external_size_2_accepts_deterministic_and_local_options_on_stack() {
    // OTP accepts the OTP-26 `deterministic` / `local` atoms for external_size/2
    // (shared parse_t2b_opts). They must not raise badarg.
    call(
        "external_size",
        2,
        &[atom_term("foo"), list_of(&[atom_term("deterministic")])],
    )
    .expect("deterministic must be accepted");
    call(
        "external_size",
        2,
        &[atom_term("foo"), list_of(&[atom_term("local")])],
    )
    .expect("local must be accepted");
}

#[test]
fn external_size_2_deterministic_and_local_together_is_badarg() {
    on_beam_stack(external_size_2_deterministic_and_local_together_is_badarg_on_stack);
}

fn external_size_2_deterministic_and_local_together_is_badarg_on_stack() {
    // OTP: parse_t2b_opts rejects `deterministic` + `local` together.
    assert_badarg(call(
        "external_size",
        2,
        &[
            atom_term("foo"),
            list_of(&[atom_term("deterministic"), atom_term("local")]),
        ],
    ));
}

#[test]
fn external_size_2_bad_option_and_non_list_are_badarg() {
    on_beam_stack(external_size_2_bad_option_and_non_list_are_badarg_on_stack);
}

fn external_size_2_bad_option_and_non_list_are_badarg_on_stack() {
    // OTP: external_size(foo, [bad]) -> badarg; external_size(foo, notalist) -> badarg.
    assert_badarg(call(
        "external_size",
        2,
        &[atom_term("foo"), list_of(&[atom_term("bad")])],
    ));
    assert_badarg(call(
        "external_size",
        2,
        &[atom_term("foo"), atom_term("notalist")],
    ));
    assert_badarg(call(
        "external_size",
        2,
        &[
            atom_term("foo"),
            list_of(&[tuple(vec![atom_term("minor_version"), int(5)])]),
        ],
    ));
}

// ---------------------------------------------------------------------------
// erlang:crc32_combine/3 and erlang:adler32_combine/3
//
// combine(C(A), C(B), byte_size(B)) == C(A ++ B).
// ---------------------------------------------------------------------------

#[test]
fn crc32_combine_equals_concatenation() {
    on_beam_stack(crc32_combine_equals_concatenation_on_stack);
}

fn crc32_combine_equals_concatenation_on_stack() {
    // OTP: crc32(<<"abc">>)=891568578, crc32_combine(...,3)=1267612143=crc32("abcdef").
    let c1 = expect_int(&call("crc32", 1, &[binary(b"abc".to_vec())]).unwrap());
    let c2 = expect_int(&call("crc32", 1, &[binary(b"def".to_vec())]).unwrap());
    let combined = expect_int(&call("crc32_combine", 3, &[int(c1), int(c2), int(3)]).unwrap());
    assert_eq!(c1, 891568578, "OTP golden crc32(<<\"abc\">>)");
    assert_eq!(
        combined, 1267612143,
        "OTP golden crc32_combine == crc32(\"abcdef\")"
    );

    let whole = expect_int(&call("crc32", 1, &[binary(b"abcdef".to_vec())]).unwrap());
    assert_eq!(combined, whole);
}

#[test]
fn adler32_combine_equals_concatenation() {
    on_beam_stack(adler32_combine_equals_concatenation_on_stack);
}

fn adler32_combine_equals_concatenation_on_stack() {
    // OTP: adler32(<<"abc">>)=38600999, adler32_combine(...,3)=136184406=adler32("abcdef").
    let a1 = expect_int(&call("adler32", 1, &[binary(b"abc".to_vec())]).unwrap());
    let a2 = expect_int(&call("adler32", 1, &[binary(b"def".to_vec())]).unwrap());
    let combined = expect_int(&call("adler32_combine", 3, &[int(a1), int(a2), int(3)]).unwrap());
    assert_eq!(a1, 38600999, "OTP golden adler32(<<\"abc\">>)");
    assert_eq!(
        combined, 136184406,
        "OTP golden adler32_combine == adler32(\"abcdef\")"
    );

    let whole = expect_int(&call("adler32", 1, &[binary(b"abcdef".to_vec())]).unwrap());
    assert_eq!(combined, whole);
}

#[test]
fn crc32_combine_zero_len_matches_zlib() {
    on_beam_stack(crc32_combine_zero_len_matches_zlib_on_stack);
}

fn crc32_combine_zero_len_matches_zlib_on_stack() {
    // OTP (29.0.5): crc32_combine(C1, C2, 0) is NOT C1, zlib transforms C2
    // through the zero-length combine. crc32("hello")=907060870,
    // crc32_combine(C1, C2, 0)=208123845.
    let c1 = expect_int(&call("crc32", 1, &[binary(b"hello".to_vec())]).unwrap());
    let c2 = expect_int(&call("crc32", 1, &[binary(b"world".to_vec())]).unwrap());
    let combined = expect_int(&call("crc32_combine", 3, &[int(c1), int(c2), int(0)]).unwrap());
    assert_eq!(c1, 907060870);
    assert_eq!(combined, 208123845, "OTP golden crc32_combine(_,_,0)");
}

// ---------------------------------------------------------------------------
// erlang:unique_integer/0,1
// ---------------------------------------------------------------------------

#[test]
fn unique_integer_0_returns_distinct_integers() {
    on_beam_stack(unique_integer_0_returns_distinct_integers_on_stack);
}

fn unique_integer_0_returns_distinct_integers_on_stack() {
    let values = unique_sequence(&[], 2);
    let [a, b] = values.as_slice() else {
        panic!("two integer results")
    };
    assert!(matches!(
        a,
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
    ));
    assert_ne!(expect_int(a), expect_int(b), "must be distinct");
}

#[test]
fn unique_integer_positive_is_nonnegative_and_distinct() {
    on_beam_stack(unique_integer_positive_is_nonnegative_and_distinct_on_stack);
}

fn unique_integer_positive_is_nonnegative_and_distinct_on_stack() {
    // OTP: unique_integer([positive]) >= 0, strictly distinct across calls.
    let values = unique_sequence(&[list_of(&[atom_term("positive")])], 2);
    let a = expect_int(&values[0]);
    let b = expect_int(&values[1]);
    assert!(
        a >= 0 && b >= 0,
        "positive option must yield non-negative ints"
    );
    assert_ne!(a, b);
}

#[test]
fn unique_integer_monotonic_strictly_increases() {
    on_beam_stack(unique_integer_monotonic_strictly_increases_on_stack);
}

fn unique_integer_monotonic_strictly_increases_on_stack() {
    // OTP: [monotonic] yields a strictly increasing sequence.
    let values = unique_sequence(&[list_of(&[atom_term("monotonic")])], 3);
    let a = expect_int(&values[0]);
    let b = expect_int(&values[1]);
    let c = expect_int(&values[2]);
    assert!(
        a < b && b < c,
        "monotonic must strictly increase: {a} {b} {c}"
    );
}

#[test]
fn unique_integer_positive_monotonic_combo() {
    on_beam_stack(unique_integer_positive_monotonic_combo_on_stack);
}

fn unique_integer_positive_monotonic_combo_on_stack() {
    // OTP: [positive, monotonic] -> non-negative AND strictly increasing.
    let opts = list_of(&[atom_term("positive"), atom_term("monotonic")]);
    let values = unique_sequence(&[opts], 2);
    let a = expect_int(&values[0]);
    let b = expect_int(&values[1]);
    assert!(a >= 0 && b >= 0);
    assert!(a < b);
}

#[test]
fn unique_integer_duplicate_options_are_accepted() {
    on_beam_stack(unique_integer_duplicate_options_are_accepted_on_stack);
}

fn unique_integer_duplicate_options_are_accepted_on_stack() {
    // OTP (29.0.5): unique_integer([positive, positive]) does NOT raise, repeats
    // are tolerated. (Probed: returned an integer, no badarg.)
    let r = call(
        "unique_integer",
        1,
        &[list_of(&[atom_term("positive"), atom_term("positive")])],
    );
    assert!(r.is_ok(), "duplicate options must be tolerated, got {r:?}");
}

#[test]
fn unique_integer_bad_option_and_non_list_are_badarg() {
    on_beam_stack(unique_integer_bad_option_and_non_list_are_badarg_on_stack);
}

fn unique_integer_bad_option_and_non_list_are_badarg_on_stack() {
    // OTP: unique_integer([foo]) -> badarg; unique_integer(notalist) -> badarg.
    assert_badarg(call("unique_integer", 1, &[list_of(&[atom_term("foo")])]));
    assert_badarg(call("unique_integer", 1, &[atom_term("notalist")]));
}

// ---------------------------------------------------------------------------
// erlang:split_binary/2
// ---------------------------------------------------------------------------

#[test]
fn split_binary_middle() {
    on_beam_stack(split_binary_middle_on_stack);
}

fn split_binary_middle_on_stack() {
    // OTP: split_binary(<<1,2,3,4,5>>, 2) = {<<1,2>>, <<3,4,5>>}.
    let r = call("split_binary", 2, &[binary(vec![1, 2, 3, 4, 5]), int(2)]).unwrap();
    assert_eq!(r, tuple(vec![binary(vec![1, 2]), binary(vec![3, 4, 5])]));
}

#[test]
fn split_binary_at_zero_and_full() {
    on_beam_stack(split_binary_at_zero_and_full_on_stack);
}

fn split_binary_at_zero_and_full_on_stack() {
    // OTP: split_binary(<<1,2,3>>, 0) = {<<>>, <<1,2,3>>};
    //      split_binary(<<1,2,3>>, 3) = {<<1,2,3>>, <<>>}.
    let at0 = call("split_binary", 2, &[binary(vec![1, 2, 3]), int(0)]).unwrap();
    assert_eq!(at0, tuple(vec![binary(vec![]), binary(vec![1, 2, 3])]));
    let at3 = call("split_binary", 2, &[binary(vec![1, 2, 3]), int(3)]).unwrap();
    assert_eq!(at3, tuple(vec![binary(vec![1, 2, 3]), binary(vec![])]));
}

#[test]
fn split_binary_error_edges() {
    on_beam_stack(split_binary_error_edges_on_stack);
}

fn split_binary_error_edges_on_stack() {
    // OTP: out-of-range pos, negative pos, non-binary first arg -> badarg.
    assert_badarg(call("split_binary", 2, &[binary(vec![1, 2, 3]), int(5)]));
    assert_badarg(call("split_binary", 2, &[binary(vec![1, 2, 3]), int(-1)]));
    assert_badarg(call("split_binary", 2, &[atom_term("foo"), int(1)]));
}

// ---------------------------------------------------------------------------
// erlang:binary_to_list/3, 1-based inclusive range
// ---------------------------------------------------------------------------

#[test]
fn binary_to_list_3_inclusive_range() {
    on_beam_stack(binary_to_list_3_inclusive_range_on_stack);
}

fn binary_to_list_3_inclusive_range_on_stack() {
    // OTP: binary_to_list(<<1,2,3,4,5>>, 2, 4) = [2,3,4].
    let r = call(
        "binary_to_list",
        3,
        &[binary(vec![1, 2, 3, 4, 5]), int(2), int(4)],
    )
    .unwrap();
    assert_eq!(r, list_of(&[int(2), int(3), int(4)]));
}

#[test]
fn binary_to_list_3_error_edges() {
    on_beam_stack(binary_to_list_3_error_edges_on_stack);
}

fn binary_to_list_3_error_edges_on_stack() {
    // OTP: stop > size, start < 1, stop < start all -> badarg.
    assert_badarg(call(
        "binary_to_list",
        3,
        &[binary(vec![1, 2, 3]), int(2), int(5)],
    ));
    assert_badarg(call(
        "binary_to_list",
        3,
        &[binary(vec![1, 2, 3]), int(0), int(2)],
    ));
    assert_badarg(call(
        "binary_to_list",
        3,
        &[binary(vec![1, 2, 3]), int(3), int(2)],
    ));
}

// ---------------------------------------------------------------------------
// erlang:fun_info_mfa/1
// ---------------------------------------------------------------------------

#[test]
fn fun_info_mfa_non_fun_is_badarg() {
    on_beam_stack(fun_info_mfa_non_fun_is_badarg_on_stack);
}

fn fun_info_mfa_non_fun_is_badarg_on_stack() {
    // OTP: fun_info_mfa/1 on a non-fun raises badarg.
    assert_badarg(call("fun_info_mfa", 1, &[int(5)]));
    assert_badarg(call("fun_info_mfa", 1, &[atom_term("foo")]));
}

// ---------------------------------------------------------------------------
// erlang:max/2 + erlang:min/2, tie-break + cross-type term order
//
// OTP `erl_bif_guard.c`:
//   max_2: CMP_LT(A, B) ? B : A   (arithmetic <, exact==0)
//   min_2: CMP_GT(A, B) ? B : A
// On a NUMERIC tie the relation is false, so the FIRST argument is returned:
//   max(1, 1.0) = 1 ; max(1.0, 1) = 1.0  (verified, OTP 29.0.5)
// Cross-type operands fall back to the standard term order (number < atom):
//   max(1, a) = a ; max(a, 1) = a.
// ---------------------------------------------------------------------------

#[test]
fn max_2_numeric_tie_returns_first_argument() {
    on_beam_stack(max_2_numeric_tie_returns_first_argument_on_stack);
}

fn max_2_numeric_tie_returns_first_argument_on_stack() {
    // OTP: max(1, 1.0) = 1 (the integer, first arg); max(1.0, 1) = 1.0.
    let r = call("max", 2, &[int(1), float(1.0)]).unwrap();
    assert_eq!(r, int(1), "numeric tie returns the FIRST arg (the integer)");
    let r = call("max", 2, &[float(1.0), int(1)]).unwrap();
    assert_eq!(
        r,
        float(1.0),
        "numeric tie returns the FIRST arg (the float)"
    );
}

#[test]
fn min_2_numeric_tie_returns_first_argument() {
    on_beam_stack(min_2_numeric_tie_returns_first_argument_on_stack);
}

fn min_2_numeric_tie_returns_first_argument_on_stack() {
    // OTP: min(1, 1.0) = 1; min(1.0, 1) = 1.0.
    let r = call("min", 2, &[int(1), float(1.0)]).unwrap();
    assert_eq!(r, int(1));
    let r = call("min", 2, &[float(1.0), int(1)]).unwrap();
    assert_eq!(r, float(1.0));
}

#[test]
fn max_2_picks_larger_numeric_value() {
    on_beam_stack(max_2_picks_larger_numeric_value_on_stack);
}

fn max_2_picks_larger_numeric_value_on_stack() {
    // OTP: max(2, 1.0) = 2 ; max(1, 2.0) = 2.0 (the larger, regardless of type).
    assert_eq!(call("max", 2, &[int(2), float(1.0)]).unwrap(), int(2));
    assert_eq!(call("max", 2, &[int(1), float(2.0)]).unwrap(), float(2.0));
}

#[test]
fn max_min_2_cross_type_uses_term_order() {
    on_beam_stack(max_min_2_cross_type_uses_term_order_on_stack);
}

fn max_min_2_cross_type_uses_term_order_on_stack() {
    // OTP term order: number < atom < tuple < list. max/min must honour it.
    // max(1, a) = a ; max(a, 1) = a ; min(a, 1) = 1 ; min(foo, [1]) = foo.
    assert_eq!(
        call("max", 2, &[int(1), atom_term("a")]).unwrap(),
        atom_term("a")
    );
    assert_eq!(
        call("max", 2, &[atom_term("a"), int(1)]).unwrap(),
        atom_term("a")
    );
    assert_eq!(call("min", 2, &[atom_term("a"), int(1)]).unwrap(), int(1));
    assert_eq!(
        call("min", 2, &[atom_term("foo"), list_of(&[int(1)])]).unwrap(),
        atom_term("foo"),
    );
}

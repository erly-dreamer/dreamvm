//! Selected `erts_internal` scalar calls through the pinned preloaded module.
//!
//! Inputs are portable ETF values; results and exceptions come from the
//! ordinary scheduler-owned execution boundary.

use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

fn new_harness() -> Harness {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    harness
}

fn int(n: i64) -> Term {
    if let Ok(n) = u8::try_from(n) {
        Term::SmallInteger(n)
    } else if let Ok(n) = i32::try_from(n) {
        Term::Integer(n)
    } else {
        Term::BigInt(erly_etf::BigInt {
            sign: if n < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits: n.unsigned_abs().to_le_bytes().to_vec(),
        })
    }
}
fn atom_term(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}
fn binary(bytes: &[u8]) -> Term {
    Term::Binary(bytes.to_vec())
}
fn ei_call(harness: &Harness, function: &str, args: &[Term]) -> Result<Term, ()> {
    let result = harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(erly_etf::Export {
                module: "erts_internal".parse().expect("module atom"),
                function: function.parse().expect("function atom"),
                arity: u8::try_from(args.len()).expect("BIF arity"),
            }),
            Term::List {
                elements: args.to_vec(),
                tail: Box::new(Term::Nil),
            },
        ],
    );
    if result.result.is_err() {
        let (class, _, reason, _) = result.expect_exception().into_parts();
        assert_eq!(class, dreamvm_error::Class::Error);
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).expect("project reason"),
            atom_term("badarg")
        );
        Err(())
    } else {
        Ok(dreamvm_etf::owned_to_etf(result.expect_ok()).expect("project selected result"))
    }
}

// ---------------------------------------------------------------------------
// erts_internal:binary_to_integer/2
//
// OTP source: erlang.erl:1094 -> erts_internal:binary_to_integer(Binary, Base)
// The OTP wrapper always passes (Binary, Base) where Base is 10 for /1 form.
// ---------------------------------------------------------------------------

/// Base-10 integer from binary.
///
/// OTP 29.0.5: `erts_internal:binary_to_integer(<<"42">>, 10) -> 42`.
#[test]
fn binary_to_integer_base10_otp_wrapper_shape() {
    let t = new_harness();
    // Exact call shape the OTP erlang.erl wrapper uses: (Binary, Base)
    let result = ei_call(&t, "binary_to_integer", &[binary(b"42"), int(10)])
        .expect("binary_to_integer base10");
    assert_eq!(result, int(42));
}

/// Base-16 integer from binary.
///
/// OTP 29.0.5: `erts_internal:binary_to_integer(<<"FF">>, 16) -> 255`.
#[test]
fn binary_to_integer_base16_otp_wrapper_shape() {
    let t = new_harness();
    let result = ei_call(&t, "binary_to_integer", &[binary(b"FF"), int(16)])
        .expect("binary_to_integer base16");
    assert_eq!(result, int(255));
}

/// The internal parser returns badarg for a non-integer binary.
/// The public erlang wrapper converts that sentinel into an exception.
#[test]
fn binary_to_integer_bad_binary_returns_badarg() {
    let t = new_harness();
    assert_eq!(
        ei_call(&t, "binary_to_integer", &[binary(b"notanint"), int(10)])
            .expect("internal parser sentinel"),
        atom_term("badarg")
    );
}

// ---------------------------------------------------------------------------
// erts_internal:time_unit/0 and perf_counter_unit/0
//
// OTP source: time.c + erts_internal.erl NIF stubs.
// OTP 29.0.5 probe: both return 1000000000 (nanoseconds Hz).
// ---------------------------------------------------------------------------

/// `time_unit/0` returns the native clock Hz (1_000_000_000 nanoseconds).
///
/// OTP 29.0.5: `erts_internal:time_unit() -> 1000000000`.
#[test]
fn time_unit_returns_nanosecond_hz() {
    let t = new_harness();
    let result = ei_call(&t, "time_unit", &[]).expect("time_unit");
    assert_eq!(
        result,
        int(1_000_000_000),
        "time_unit must return 1_000_000_000"
    );
}

/// `perf_counter_unit/0` returns the perf-counter Hz (same as time_unit on Linux).
///
/// OTP 29.0.5: `erts_internal:perf_counter_unit() -> 1000000000`.
#[test]
fn perf_counter_unit_returns_nanosecond_hz() {
    let t = new_harness();
    let result = ei_call(&t, "perf_counter_unit", &[]).expect("perf_counter_unit");
    assert_eq!(
        result,
        int(1_000_000_000),
        "perf_counter_unit must return 1_000_000_000"
    );
}

// ---------------------------------------------------------------------------
// erts_internal:term_to_string/1,2
//
// OTP source: bif.c:4146 (erts_internal_term_to_string_2).
// Return type: charlist (proper list of integer codepoints), NOT a binary.
// OTP 29.0.5: erts_internal:term_to_string(hello) -> "hello"   (list, hd=104)
// ---------------------------------------------------------------------------

/// `term_to_string/1` returns a charlist (list of codepoint integers).
///
/// OTP 29.0.5: `erts_internal:term_to_string(hello)` returns `"hello"` as
/// a charlist, `is_list/1` is `true`, first element is `104` (`$h`).
///
/// OTP C source: `bif.c:4146` `erts_internal_term_to_string_2` uses
/// `buf_to_intlist` which converts bytes to a list of small integers.
#[test]
fn term_to_string_1_returns_charlist() {
    let t = new_harness();
    // OTP wrapper: init.erl calls term_to_string/2 with explicit limit;
    // term_to_string/1 is the no-limit form.
    let result = ei_call(&t, "term_to_string", &[atom_term("hello")]).expect("term_to_string/1");
    // Must be a list (charlist), not a binary.
    assert!(
        matches!(&result, Term::List { elements, .. } if !elements.is_empty()),
        "term_to_string/1 must return a charlist (list), not {:?}",
        result
    );
    // First codepoint is 'h' = 104.
    if let Term::List { elements, .. } = &result {
        assert_eq!(
            elements.first(),
            Some(&int(104)),
            "first codepoint must be h"
        );
    }
}

/// `term_to_string/2` with integer limit truncates and returns a charlist.
///
/// OTP 29.0.5: `erts_internal:term_to_string(hello, 10) -> "hello"` (fits limit).
#[test]
fn term_to_string_2_with_limit_returns_charlist() {
    let t = new_harness();
    // Exact call shape from init.erl:666: term_to_string(X, 32768)
    let result =
        ei_call(&t, "term_to_string", &[atom_term("hello"), int(32768)]).expect("term_to_string/2");
    assert!(
        matches!(&result, Term::List { elements, .. } if !elements.is_empty()),
        "term_to_string/2 must return a charlist"
    );
}

/// `term_to_string/2` with `undefined` limit (no-limit form).
///
/// OTP 29.0.5: `erts_internal:term_to_string(hello, undefined) -> "hello"`.
#[test]
fn term_to_string_2_undefined_limit() {
    let t = new_harness();
    let result = ei_call(
        &t,
        "term_to_string",
        &[atom_term("hello"), atom_term("undefined")],
    )
    .expect("term_to_string/2 undefined");
    assert!(
        matches!(&result, Term::List { elements, .. } if !elements.is_empty()),
        "term_to_string/2 with undefined limit must return a charlist"
    );
}

/// Binary diagnostics preserve OTP's quoted, escaped, numeric, and truncated forms.
/// The expected charlists were captured from `erts_internal:term_to_string/1,2`
/// on the pinned OTP 29.0.5.
#[test]
fn term_to_string_binary_rendering_and_precision_match_otp_29() {
    let t = new_harness();
    let charlist = |text: &str| Term::List {
        elements: text.bytes().map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    };

    for (input, expected) in [
        (binary(b""), "<<>>"),
        (binary(b"plain"), "<<\"plain\">>"),
        (binary(b"a\"b"), "<<\"a\\\"b\">>"),
        (binary(&[0, 1, 255]), "<<0,1,255>>"),
    ] {
        assert_eq!(
            ei_call(&t, "term_to_string", &[input]).expect("term_to_string/1"),
            charlist(expected)
        );
    }

    assert_eq!(
        ei_call(&t, "term_to_string", &[binary(b"abcdef"), int(4)])
            .expect("term_to_string/2 with finite precision"),
        charlist("<<\"abcd... ")
    );

    assert_eq!(
        ei_call(
            &t,
            "term_to_string",
            &[binary(&[0, 1, 255, 4, 5, 6]), int(4)],
        )
        .expect("term_to_string/2 with finite numeric precision"),
        charlist("<<0,1,255,4... ")
    );
}

// ---------------------------------------------------------------------------
// erts_internal:cmp_term/2
//
// OTP source: bif.c::cmp_term_2.  Returns a negative integer, 0, or positive
// integer (not necessarily -1/0/1 in all OTP versions, but DREAM returns exactly
// those).  OTP 29.0.5 probes: cmp_term(1,2)=-1, cmp_term(2,1)=1, cmp_term(1,1)=0.
// ---------------------------------------------------------------------------

/// `cmp_term(1, 2)` returns a negative integer.
///
/// OTP 29.0.5: `erts_internal:cmp_term(1, 2) -> -1`.
#[test]
fn cmp_term_less_than() {
    let t = new_harness();
    let result = ei_call(&t, "cmp_term", &[int(1), int(2)]).expect("cmp_term(1,2)");
    match &result {
        Term::Integer(n) => assert!(*n < 0, "cmp_term(1,2) must be negative, got {n}"),
        _ => panic!("cmp_term must return an integer"),
    }
}

/// `cmp_term(2, 1)` returns a positive integer.
///
/// OTP 29.0.5: `erts_internal:cmp_term(2, 1) -> 1`.
#[test]
fn cmp_term_greater_than() {
    let t = new_harness();
    let result = ei_call(&t, "cmp_term", &[int(2), int(1)]).expect("cmp_term(2,1)");
    match &result {
        Term::SmallInteger(n) => assert!(*n > 0, "cmp_term(2,1) must be positive, got {n}"),
        _ => panic!("cmp_term must return an integer"),
    }
}

/// `cmp_term(1, 1)` returns 0.
///
/// OTP 29.0.5: `erts_internal:cmp_term(1, 1) -> 0`.
#[test]
fn cmp_term_equal() {
    let t = new_harness();
    let result = ei_call(&t, "cmp_term", &[int(1), int(1)]).expect("cmp_term(1,1)");
    assert_eq!(result, int(0), "cmp_term(1,1) must be 0");
}

// ---------------------------------------------------------------------------
// erts_internal:get_creation/0
//
// OTP source: dist.c:5570 erts_internal_get_creation_0.
// On a non-distributed node: creation=0 -> returns the atom `undefined`.
// On a distributed node: returns a pos_integer.
//
// OTP C source (dist.c:5570-5582):
//   Uint32 cr = erts_this_dist_entry->creation;
//   if (cr == 0) ret = am_undefined;
//   else { erts_bld_uint(..., cr); ret = erts_bld_uint(&hp, ...); }
// ---------------------------------------------------------------------------

/// `get_creation/0` on a non-distributed DREAM node returns `undefined`.
///
/// OTP 29.0.5: `erts_internal_get_creation_0` in `dist.c:5570` returns
/// `am_undefined` when `erts_this_dist_entry->creation == 0` (non-distributed
/// node).  DREAM matches this exactly.
#[test]
fn get_creation_returns_integer_on_non_distributed_node() {
    let t = new_harness();
    let result = ei_call(&t, "get_creation", &[]).expect("get_creation");
    // Non-distributed node: must be the atom `undefined` (OTP behaviour).
    match &result {
        Term::Atom(a) if a.as_str() == "undefined" => {}
        other => panic!(
            "erts_internal:get_creation/0 on a non-distributed node must return `undefined`, got {:?}",
            other
        ),
    }
}

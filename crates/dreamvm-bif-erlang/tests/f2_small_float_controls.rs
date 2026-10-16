//! Direct selected-provider controls for F0002's Small -> f64 projection.
//! The values are immediate i61 words, not ETF BigInts or floats.

use dreamvm_bif_traits::ExceptionSpec;
use erly_etf::{EtfFloat, Term};
use std::fmt::Debug;

#[path = "support/selected_bif.rs"]
mod selected_bif;

fn small_call(
    module: &str,
    function: &str,
    small_prefix: &[i64],
    trailing: &[Term],
) -> Result<Term, ExceptionSpec> {
    selected_bif::call_small_prefix(
        &dreamvm_bif_erlang::BifTable::new(),
        module,
        function,
        small_prefix,
        trailing,
    )
}

fn float(value: f64) -> Term {
    Term::Float(EtfFloat::try_from(value).expect("finite float control"))
}

fn assert_float_bits(result: Result<Term, ExceptionSpec>, expected: u64) {
    let value = match result.expect("selected provider returns a float") {
        Term::Float(value) => value.value(),
        other => panic!("expected float result, got {other:?}"),
    };
    assert_eq!(value.to_bits(), expected, "unexpected IEEE-754 bits");
}

fn assert_error<T: Debug>(result: Result<T, ExceptionSpec>, expected: ExceptionSpec) {
    assert_eq!(result.unwrap_err(), expected);
}

#[test]
fn math_floor_projects_representable_small_integers_to_exact_bits() {
    // The exact expectations match pinned-OTP tie/neighbor cases already
    // captured by the boxed controls; these inputs instead enter as i61 Small.
    for (integer, expected) in [
        (9_007_199_254_740_993, 0x4340_0000_0000_0000),
        (9_007_199_254_740_994, 0x4340_0000_0000_0001),
        (9_007_199_254_740_995, 0x4340_0000_0000_0002),
        (-9_007_199_254_740_993, 0xc340_0000_0000_0000),
    ] {
        assert_float_bits(small_call("math", "floor", &[integer], &[]), expected);
    }
    assert_error(
        small_call("math", "sqrt", &[-1], &[]),
        ExceptionSpec::Badarith,
    );
}

#[test]
fn erlang_float_and_division_cover_small_operands_on_both_sides() {
    for (integer, expected) in [
        (9_007_199_254_740_993, 0x4340_0000_0000_0000),
        (9_007_199_254_740_994, 0x4340_0000_0000_0001),
        (9_007_199_254_740_995, 0x4340_0000_0000_0002),
        (-9_007_199_254_740_993, 0xc340_0000_0000_0000),
    ] {
        assert_float_bits(small_call("erlang", "float", &[integer], &[]), expected);
        assert_float_bits(
            small_call("erlang", "/", &[integer], &[Term::SmallInteger(1)]),
            expected,
        );
        assert_float_bits(
            small_call("erlang", "/", &[integer], &[float(1.0)]),
            expected,
        );
    }
    // The changed right-operand projection also sees its tie at 2^53.
    assert_float_bits(
        small_call("erlang", "/", &[1, 9_007_199_254_740_993], &[]),
        0x3ca0_0000_0000_0000,
    );
    assert_error(
        small_call(
            "erlang",
            "/",
            &[9_007_199_254_740_993],
            &[Term::SmallInteger(0)],
        ),
        ExceptionSpec::Badarith,
    );
}

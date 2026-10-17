//! `NativeCall::return_small` for values beyond the fixnum range.
//!
//! A user BIF returns machine integers such as nanosecond timestamps; those
//! must reach the caller as bignums, as `enif_make_int64` does, not as an error.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_test_harness::Harness;
use erly_etf::{BigInt, Export, Sign, Term};
use erly_symbols::Atom;

macro_rules! probe {
    ($name:ident, $value:expr) => {
        #[bif(module = "return_small_probe", arity = 0)]
        fn $name<'call>(
            call: &mut NativeCall<'call>,
            args: BifArgs<'call>,
        ) -> NativeOutcome<'call> {
            call.return_small(args, $value)
                .expect("an i64 always has a representation")
        }
    };
}

probe!(max, i64::MAX);
probe!(min, i64::MIN);
probe!(just_beyond_fixnum, 1 << 60);
probe!(largest_fixnum, (1 << 60) - 1);

fn call(function: &str) -> Term {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    let result = harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(Export {
                module: Atom::known("return_small_probe"),
                function: Atom::from_utf8(function.as_bytes()).expect("function atom"),
                arity: 0,
            }),
            Term::Nil,
        ],
    );
    dreamvm_etf::owned_to_etf(result.expect_ok()).expect("project result")
}

fn big(sign: Sign, magnitude: u64) -> Term {
    let mut digits = magnitude.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt { sign, digits })
}

#[test]
fn values_beyond_the_fixnum_range_become_bignums() {
    assert_eq!(call("max"), big(Sign::Positive, i64::MAX as u64));
    assert_eq!(call("min"), big(Sign::Negative, 1 << 63));
    assert_eq!(call("just_beyond_fixnum"), big(Sign::Positive, 1 << 60));
}

#[test]
fn the_largest_fixnum_keeps_its_value() {
    // A 60-bit value is past INTEGER_EXT, so it projects as a small bignum.
    assert_eq!(call("largest_fixnum"), big(Sign::Positive, (1 << 60) - 1));
}

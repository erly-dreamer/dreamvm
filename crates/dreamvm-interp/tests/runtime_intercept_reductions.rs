//! Real-BEAM proof for canonical atom-provider accounting.
//!
//! OTP 29's `binary_to_atom/1` is an Erlang wrapper around the `/2` C BIF.
//! DREAM executes that actual wrapper and serves the emulator leaf through
//! its lexical process provider, retaining the original call and return cost.
//! This fixture brackets repeated calls with the BEAM-visible reduction count.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm::Vm;
use erly_etf::Term;

const FIXTURE: &[u8] = include_bytes!("fixtures/runtime_intercept_reductions.beam");

#[test]
fn binary_to_atom_one_arity_retains_otp_wrapper_cost_from_real_beam() {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("erlang").unwrap())
        .expect("the actual one-argument Erlang wrapper is admitted");
    vm.load_bytes(FIXTURE).expect("fixture loads");
    let iterations = 100_i64;
    let result = vm
        .run_scheduled_etf(
            "runtime_intercept_reductions",
            "compare_binary_to_atom",
            &[
                Term::Binary(b"runtime_intercept_reduction_atom".to_vec()),
                integer(iterations),
            ],
        )
        .map(portable)
        .expect("fixture runs");
    let Term::Tuple(parts) = &result else {
        panic!("expected {{One, Two}}, got {result:?}");
    };
    let one = small_integer(&parts[0]).expect("first reduction delta is an integer");
    let two = small_integer(&parts[1]).expect("second reduction delta is an integer");

    // There are N recursive iterations plus the base-case conversion. The
    // `/1` wrapper adds its own function ingress and return per conversion.
    // Ordinary moves carry no reduction debit. Keep the original lower
    // bound while allowing measurement-boundary bookkeeping.
    assert!(
        one - two >= iterations - 5,
        "binary_to_atom/1 must retain its two-reduction wrapper slope: one={one}, two={two}"
    );
}

#[test]
fn atom_name_validation_and_existing_lookup_preserve_otp_precedence() {
    use dreamvm_error::Class;
    use dreamvm_test_harness::CallResult;

    fn atom(name: &str) -> Term {
        Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("test atom"))
    }
    fn invoke(harness: &Vm, function: &str, args: &[Term]) -> CallResult {
        CallResult {
            result: harness.run_scheduled_etf(
                "runtime_intercept_reductions",
                "invoke_erlang",
                &[
                    atom(function),
                    Term::List {
                        elements: args.to_vec(),
                        tail: Box::new(Term::Nil),
                    },
                ],
            ),
        }
    }
    fn chars(bytes: &[u8], tail: Term) -> Term {
        Term::List {
            elements: bytes.iter().map(|byte| integer(i64::from(*byte))).collect(),
            tail: Box::new(tail),
        }
    }
    fn raises(result: CallResult, reason: &str) {
        let exception = result.expect_exception();
        assert_eq!(exception.class(), Class::Error);
        assert_eq!(portable(exception.reason().clone()), atom(reason));
    }

    let mut harness = Vm::new();
    harness
        .load_bytes(FIXTURE)
        .expect("real wrapper fixture loads");
    let absent = b"interp_atom_lookup_does_not_mint_a_name";
    raises(
        invoke(
            &harness,
            "list_to_existing_atom",
            &[chars(absent, Term::Nil)],
        ),
        "badarg",
    );
    raises(
        invoke(
            &harness,
            "binary_to_existing_atom",
            &[Term::Binary(absent.to_vec()), atom("utf8")],
        ),
        "badarg",
    );
    // Failed existing lookup must not make the second lookup succeed.
    raises(
        invoke(
            &harness,
            "list_to_existing_atom",
            &[chars(absent, Term::Nil)],
        ),
        "badarg",
    );
    invoke(
        &harness,
        "binary_to_atom",
        &[Term::Binary(absent.to_vec()), atom("utf8")],
    )
    .expect_value(atom(std::str::from_utf8(absent).unwrap()));
    invoke(
        &harness,
        "list_to_existing_atom",
        &[chars(absent, Term::Nil)],
    )
    .expect_value(atom(std::str::from_utf8(absent).unwrap()));

    // The create path checks the 256th cons before its element or improper
    // tail, while existing lookup collapses that length failure to badarg.
    let long = chars(&[b'a'; 256], atom("improper_tail"));
    raises(
        invoke(&harness, "list_to_atom", std::slice::from_ref(&long)),
        "system_limit",
    );
    raises(invoke(&harness, "list_to_existing_atom", &[long]), "badarg");
    raises(
        invoke(
            &harness,
            "list_to_atom",
            &[chars(&[b'a'; 255], atom("improper_tail"))],
        ),
        "badarg",
    );
    raises(
        invoke(
            &harness,
            "binary_to_atom",
            &[Term::Binary(vec![b'a'; 256]), atom("utf8")],
        ),
        "system_limit",
    );
    raises(
        invoke(
            &harness,
            "binary_to_existing_atom",
            &[Term::Binary(vec![b'a'; 256]), atom("utf8")],
        ),
        "badarg",
    );
    raises(
        invoke(
            &harness,
            "binary_to_atom",
            &[Term::Binary(vec![0xff]), atom("utf8")],
        ),
        "badarg",
    );

    let canonical = Term::Atom(erly_symbols::Atom::from_utf8(&[0xc3, 0xa9]).expect("UTF-8 atom"));
    invoke(
        &harness,
        "binary_to_atom",
        &[Term::Binary(vec![0xe9]), atom("latin1")],
    )
    .expect_value(canonical.clone());
    invoke(
        &harness,
        "binary_to_existing_atom",
        &[Term::Binary(vec![0xc3, 0xa9]), atom("utf8")],
    )
    .expect_value(canonical);
}

#[test]
fn process_qualified_gc_bif_preserves_roots_and_caught_failure() {
    let mut vm = Vm::new();
    vm.load_bytes(FIXTURE).expect("fixture loads");
    let keep = Term::Tuple(vec![Term::Binary(vec![b'x'; 1024]), integer(37)]);
    let name = Term::Atom(erly_symbols::Atom::known("utf8"));
    for (input, expected) in [
        (
            Term::Binary(b"utf8".to_vec()),
            Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("ok")),
                name,
                keep.clone(),
            ]),
        ),
        (
            Term::Binary(b"gc_existing_atom_missing_name_20261015".to_vec()),
            Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("missing")),
                keep.clone(),
            ]),
        ),
        (
            integer(42),
            Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("missing")),
                keep.clone(),
            ]),
        ),
    ] {
        assert_eq!(
            vm.run_scheduled_etf(
                "runtime_intercept_reductions",
                "gc_existing_atom",
                &[input, keep.clone()]
            )
            .map(portable)
            .unwrap_or_else(|error| {
                if let dreamvm::VmError::CallError(inner) = &error
                    && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                        inner.as_ref()
                {
                    panic!(
                        "gc_bif raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        portable(exception.reason().clone()),
                        portable(exception.stacktrace().clone())
                    );
                }
                panic!("real gc_bif conversion failed: {error}");
            }),
            expected
        );
    }
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtime_intercept_reductions");
    let eval = format!(
        "{{module,runtime_intercept_reductions}}=code:load_abs(\"{}\"), K={{binary:copy(<<$x>>,1024),37}}, {{ok,utf8,K}}=runtime_intercept_reductions:gc_existing_atom(<<\"utf8\">>,K), {{missing,K}}=runtime_intercept_reductions:gc_existing_atom(<<\"gc_existing_atom_missing_name_20261015\">>,K), {{missing,K}}=runtime_intercept_reductions:gc_existing_atom(42,K), halt().",
        path.display()
    );
    let stock = std::process::Command::new("timeout")
        .arg("10s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-eval", &eval])
        .output()
        .expect("stock fixture runs");
    assert!(
        stock.status.success(),
        "stock failed: {}",
        String::from_utf8_lossy(&stock.stderr)
    );
}

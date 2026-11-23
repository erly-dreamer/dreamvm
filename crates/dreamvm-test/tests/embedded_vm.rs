//! The out-of-tree embedding story, top to bottom: boot a minimal VM, call a
//! real committed `.beam` fixture, replay a committed oracle, and (when an OTP
//! toolchain is present) resolve the standard library. A third-party native /
//! NIF crate author can read this file as the worked example.

use std::error::Error;
use std::time::{Duration, Instant};

use dreamvm_test::{
    EvalError, OracleParseError, OwnedTerm, TestVmError, Vm, otp_app_ebin, otp_root, replay,
};

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test value is a portable small integer")
}

/// The committed factorial oracle (base `OracleFile` shape) lives next to this
/// test. `CARGO_MANIFEST_DIR` keeps the path stable regardless of the run cwd.
fn factorial_oracle_path() -> String {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/factorial_oracle.toml"
    )
    .to_string()
}

/// Boot a minimal VM, load the committed `factorial.beam`, call `factorial:fact/1`.
/// Real bytecode, no mocks (ADR 0008 spine).
///
/// Dogfood of `#[dreamvm_test::test]`: the attribute hands the body a fresh
/// `&mut Vm`, so the `let mut vm = Vm::new();` line disappears. This is the
/// same test as the plain `#[test]` form, minus the boilerplate.
#[dreamvm_test::test]
fn minimal_vm_calls_a_real_beam_fixture(vm: &mut Vm) {
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("factorial.beam must load");

    let got = vm
        .call("factorial", "fact", &[small(10)])
        .expect("factorial:fact(10) must succeed");

    assert_eq!(
        vm.decode::<i64>(&got).unwrap(),
        3_628_800,
        "fact(10) = 3628800"
    );
}

/// Decode a call result into a Rust type through the shipped `FromTerm` codec --
/// the round trip a native crate's typed import performs, exercised end to end.
#[dreamvm_test::test]
fn decode_reads_a_call_result_as_a_rust_type(vm: &mut Vm) {
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("factorial.beam must load");

    let result = vm
        .call("factorial", "fact", &[small(5)])
        .expect("factorial:fact(5) must succeed");
    let n: i64 = vm.decode(&result).expect("fact/1 returns an integer");

    assert_eq!(n, 120, "fact(5) = 120, decoded as i64");
}

/// Replay the committed oracle through the harness's parser + assertion path,
/// proving the reuse wiring end to end.
#[test]
fn replays_a_committed_oracle_term_for_term() {
    let mut vm = Vm::new();
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("factorial.beam must load");

    replay(&vm, "factorial", "fact", factorial_oracle_path())
        .expect("factorial oracle must replay clean");
}

#[test]
fn invalid_oracle_retains_its_parser_source() {
    let error = replay(
        &Vm::new(),
        "factorial",
        "fact",
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
    )
    .expect_err("a Cargo manifest is not an oracle file");

    assert!(matches!(&error, TestVmError::OracleParse(_)));
    assert!(
        error
            .source()
            .is_some_and(|source| source.is::<OracleParseError>()),
        "the structured oracle parser error must remain in the source chain"
    );
}

/// An unknown module surfaces as a typed `undef`, not a panic.
#[test]
fn calling_an_unloaded_module_is_a_typed_error() {
    let vm = Vm::default();
    let err = vm
        .call("no_such_module_xyz", "go", &[])
        .expect_err("an unloaded module must be an error");
    assert!(
        matches!(
            &err,
            TestVmError::Eval(EvalError::Undef { module, function, arity: 0 })
                if module == "no_such_module_xyz" && function == "go"
        ),
        "expected a typed undef, got {err:?}"
    );
}

#[test]
fn bounded_call_stops_a_non_returning_entry_and_leaves_the_vm_reusable() {
    let mut vm = Vm::new();
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("node_eval_probe"))
        .expect("node_eval_probe.beam must load");

    let timeout = Duration::from_millis(20);
    let started = Instant::now();
    let error = vm
        .call_with_timeout("node_eval_probe", "stuck", &[], timeout)
        .expect_err("stuck/0 must reach the call deadline");
    assert!(
        matches!(error, TestVmError::CallTimeout { timeout: actual } if actual == timeout),
        "the deadline must remain available in the typed error: {error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a reducible BEAM receive must cancel and join promptly"
    );

    let result = vm
        .call_with_timeout(
            "node_eval_probe",
            "add",
            &[small(20), small(22)],
            Duration::from_secs(1),
        )
        .expect("the same facade must start a clean runtime after timeout");
    assert_eq!(vm.decode::<i64>(&result).unwrap(), 42);
}

/// The realistic `_with_otp` shape: load your own module, and its OTP callee
/// lazy-loads from the resolved code path. `sieve:run/1` calls `lists:seq/2`;
/// under `new()` that would `undef`, but with OTP on the path `lists.beam`
/// resolves on first reference. Self-skips cleanly on a box without an OTP
/// toolchain.
#[test]
fn with_otp_lazy_loads_an_otp_callee_or_skips() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!(
                "SKIP with_otp_lazy_loads_an_otp_callee_or_skips: no OTP \
                 toolchain (set DREAM_OTP_ROOT or put `erl` on PATH)"
            );
            return;
        }
        Err(e) => panic!("unexpected error resolving OTP: {e}"),
    };

    // The entry module must be loaded; its cross-module OTP callee lazy-loads.
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("sieve"))
        .expect("sieve.beam must load");

    let got = vm
        .call("sieve", "run", &[small(10)])
        .expect("sieve:run(10) must succeed once lists:seq lazy-loads from OTP");

    // Sieve of Eratosthenes up to 10 -> [2, 3, 5, 7].
    assert_eq!(
        vm.decode::<Vec<i64>>(&got)
            .expect("sieve:run/1 returns a proper list"),
        vec![2, 3, 5, 7],
        "sieve:run(10) = [2, 3, 5, 7]"
    );
}

#[test]
fn otp_discovery_finds_applications_without_versioned_paths() {
    let root = match otp_root() {
        Ok(root) => root,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP otp discovery test: no OTP installation available");
            return;
        }
        Err(error) => panic!("unexpected OTP discovery error: {error}"),
    };

    let stdlib = otp_app_ebin("stdlib").expect("selected OTP must contain stdlib");
    assert!(stdlib.starts_with(root.join("lib")));
    assert!(stdlib.join("lists.beam").is_file());

    let error = otp_app_ebin("dreamvm_missing_otp_application")
        .expect_err("a missing application must return a typed error");
    assert!(matches!(
        error,
        TestVmError::NoOtpApplication { app, root: error_root }
            if app == "dreamvm_missing_otp_application" && error_root == root
    ));
}

#[test]
fn call_typed_and_owned_term_from_conversions_round_trip_ergonomically() {
    let mut vm = Vm::new();
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("factorial.beam must load");
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("arith.beam must load");
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("nif_convert_fixture"))
        .expect("nif_convert_fixture.beam must load");

    // 0-arity `()`, 1-tuple `(i64,)`, and 2-tuple `(i64, i64)`:
    let pairs: Vec<(i64, String)> = vm
        .call_typed("nif_convert_fixture", "pairs", ())
        .expect("0-arity call_typed");
    assert_eq!(pairs.len(), 3);
    assert_eq!(pairs[0], (1, "one".to_owned()));

    let fact10: i64 = vm
        .call_typed("factorial", "fact", (10_i64,))
        .expect("1-tuple call_typed");
    assert_eq!(fact10, 3_628_800);

    let sum: i64 = vm
        .call_typed("arith", "add", (20_i32, 22_i64))
        .expect("2-tuple heterogeneous call_typed");
    assert_eq!(sum, 42);

    // Ergonomic `OwnedTerm::from(...)` impls (`i64`, `&str`, `String`, `bool`, `Vec<T>`, tuples):
    let echoed_str: String = vm
        .call_typed("nif_convert_fixture", "echo", (OwnedTerm::from("hello"),))
        .expect("echo &str OwnedTerm");
    assert_eq!(echoed_str, "hello");

    let echoed_owned = vm
        .call(
            "nif_convert_fixture",
            "echo",
            &[OwnedTerm::from(vec![10_i64, 20, 30])],
        )
        .expect("echo Vec<i64> OwnedTerm");
    assert_eq!(
        vm.decode::<Vec<i64>>(&echoed_owned).unwrap(),
        vec![10, 20, 30]
    );

    let bool_term = OwnedTerm::from(true);
    assert!(bool_term.decode::<bool>().unwrap());

    let tup_term = OwnedTerm::from(("tag", 99_i64, false));
    assert_eq!(
        tup_term.decode::<(String, i64, bool)>().unwrap(),
        ("tag".to_owned(), 99, false)
    );

    // Rejects malformed `.beam` bytes at `load_beam` time with `TestVmError::BeamLoad`:
    assert!(matches!(
        vm.load_beam(b"not a valid beam container"),
        Err(TestVmError::BeamLoad(_))
    ));
}

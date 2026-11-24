use std::time::{Duration, Instant};

use dreamvm_test::{
    Atom, ExceptionClass, LiveVm, OracleCallOutcome, OtpOracle, OwnedTerm, TestVmError, Vm,
};

#[test]
fn compile_erl_cache_serves_repeat_compiles_in_microseconds() {
    let vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(err) => panic!("{err}"),
    };
    const SRC: &str = "-module(cache_probe).\n-export([inc/1]).\ninc(X) -> X + 1.\n";
    let first = vm.compile_erl(SRC).expect("first compile_erl");
    assert_eq!(first.module, "cache_probe");

    let vm2 = Vm::with_otp().expect("second Vm::with_otp");
    let started = Instant::now();
    let second = vm2.compile_erl(SRC).expect("cached compile_erl");
    let elapsed = started.elapsed();
    assert_eq!(second, first);
    assert!(
        elapsed < Duration::from_millis(5),
        "cached Vm::compile_erl took {elapsed:?}, expected < 5 ms"
    );

    let live = LiveVm::with_otp().expect("LiveVm::with_otp");
    let live_started = Instant::now();
    let third = live
        .compile_erl(SRC, Duration::from_secs(5))
        .expect("cached LiveVm::compile_erl");
    assert_eq!(third, first);
    assert!(
        live_started.elapsed() < Duration::from_millis(5),
        "cached LiveVm::compile_erl took {:?}",
        live_started.elapsed()
    );
}

#[test]
fn assert_matches_otp_and_oracle_compile_fixture_verify_live_parity() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(err) => panic!("{err}"),
    };

    let fixture = OtpOracle::compile_erl_fixture(
        "-module(win_diff).\n\
         -export([sum3/1, fail_div/1]).\n\
         sum3([A, B, C | Rest]) -> [A + B + C | sum3([B, C | Rest])];\n\
         sum3(_) -> [].\n\
         fail_div(X) -> 10 div X.\n",
    )
    .expect("C-BEAM oracle compiles fixture");
    assert_eq!(fixture.module, "win_diff");
    vm.load_beam(&fixture.bytes).expect("load oracle bytecode");

    let input = OwnedTerm::encode(&vec![1_i64, 2, 3, 4, 5]).expect("encode input list");
    let out = vm
        .assert_matches_otp("win_diff", "sum3", &[input])
        .expect("DREAM and C BEAM must match on win_diff:sum3/1");
    assert_eq!(vm.decode::<Vec<i64>>(&out).unwrap(), vec![6, 9, 12]);

    let diff = vm
        .compare_with_otp("win_diff", "fail_div", &[OwnedTerm::from_i64(0)])
        .expect("compare_with_otp on raising call");
    assert!(diff.matches(), "expected matching exception, got {diff:?}");
    assert!(matches!(
        diff.dream,
        OracleCallOutcome::Raised {
            class: ExceptionClass::Error,
            ref reason,
        } if reason.decode::<Atom>().ok().as_ref().map(Atom::as_str) == Some("badarith")
    ));

    let eval_diff = vm
        .compare_with_otp_eval("lists:seq(1, 5).", Duration::from_secs(5))
        .expect("compare_with_otp_eval");
    assert!(
        eval_diff.matches(),
        "expected eval parity, got {eval_diff:?}"
    );
}

#[dreamvm_test::test(otp)]
fn macro_otp_vm_runs_inline_and_matches_otp(vm: &mut Vm) -> Result<(), TestVmError> {
    vm.load_erl("-module(macro_otp_probe).\n-export([mul/2]).\nmul(A, B) -> A * B.\n")?;
    let out = vm.assert_matches_otp(
        "macro_otp_probe",
        "mul",
        &[OwnedTerm::from_i64(6), OwnedTerm::from_i64(7)],
    )?;
    assert_eq!(vm.decode::<i64>(&out)?, 42);
    Ok(())
}

#[dreamvm_test::test(otp)]
fn macro_otp_live_vm_receives_from_inline_erlang(vm: &mut LiveVm) -> Result<(), TestVmError> {
    vm.eval_erl("dreamvm_test_sink ! {hello, 42}.", Duration::from_secs(2))?;
    let (tag, n): (Atom, i64) = vm.assert_received();
    assert_eq!((tag.as_str(), n), ("hello", 42));
    Ok(())
}

//! Integration tests for the upgraded `#[dreamvm_test::test(...)]` attribute,
//! content-hashed `compile_erl` caching, `Vm::boot_many`, and live canonical
//! C-BEAM differential verification via `OtpOracle` / `Vm::assert_matches_otp`.

use std::time::{Duration, Instant};

use dreamvm_test::{
    Atom, EvalError, ExceptionClass, LiveVm, OracleCallOutcome, OtpOracle, OwnedTerm, SimVm,
    TestVmError, Vm,
};

#[dreamvm_test::test]
fn macro_default_live_vm_delivers_sink_message(vm: &mut LiveVm) -> Result<(), TestVmError> {
    vm.node()
        .send_blocking(vm.sink(), 123_i64)
        .expect("send to sink");
    assert_eq!(vm.assert_received::<i64>(), 123);
    Ok(())
}

#[dreamvm_test::test(sim, schedulers = 2, seeds = 3)]
fn macro_sim_unit_return_runs_across_seeds(sim: &mut SimVm) {
    sim.load_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("load arith");
    let sum: i64 = sim.call("arith", "add", &[20_i64, 22_i64], 500).unwrap();
    assert_eq!(sum, 42);
}

#[dreamvm_test::test(sim, schedulers = 4, seeds = 4)]
fn macro_sim_value_return_checks_cross_seed_equality(sim: &mut SimVm) -> i64 {
    sim.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("load factorial");
    sim.call::<i64, i64>("factorial", "fact", &[10], 500)
        .unwrap()
}

#[dreamvm_test::test(schedulers = 2, seeds = 3)]
fn macro_sim_result_return_propagates_err_and_checks_ok(
    sim: &mut SimVm,
) -> Result<i64, TestVmError> {
    sim.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))?;
    sim.call::<i64, i64>("factorial", "fact", &[8], 500)
}

#[test]
fn boot_many_creates_independent_vm_configurations() {
    let vms = Vm::boot_many(3, |idx| {
        let mut vm = Vm::new();
        if idx % 2 == 0 {
            vm.load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
                .expect("load factorial");
        } else {
            vm.load_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
                .expect("load arith");
        }
        vm
    });
    assert_eq!(vms.len(), 3);
    let f5 = vms[0]
        .call("factorial", "fact", &[OwnedTerm::from_i64(5)])
        .expect("vm[0] has factorial");
    assert_eq!(vms[0].decode::<i64>(&f5).unwrap(), 120);
    assert!(matches!(
        vms[1].call("factorial", "fact", &[OwnedTerm::from_i64(5)]),
        Err(TestVmError::Eval(EvalError::Undef { .. }))
    ));
    let sum = vms[1]
        .call(
            "arith",
            "add",
            &[OwnedTerm::from_i64(20), OwnedTerm::from_i64(22)],
        )
        .expect("vm[1] has arith");
    assert_eq!(vms[1].decode::<i64>(&sum).unwrap(), 42);
}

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

    // Second compile on a fresh Vm with the same OTP code path hits the
    // process-local content-addressed cache without booting a VM.
    let vm2 = Vm::with_otp().expect("second Vm::with_otp");
    let started = Instant::now();
    let second = vm2.compile_erl(SRC).expect("cached compile_erl");
    let elapsed = started.elapsed();
    assert_eq!(second, first);
    assert!(
        elapsed < Duration::from_millis(5),
        "cached Vm::compile_erl took {elapsed:?}, expected < 5 ms"
    );

    // LiveVm with OTP also shares the exact same cache entry.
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

    // Compile fixture bytecode with the independent canonical C-BEAM oracle.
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

    // Exception parity: division by zero raises `error:badarith` on both.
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

    // Inline expression differential.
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

#[test]
fn with_embedded_archives_resolves_modules_in_stateless_and_live_vms() {
    use std::io::Write;

    let beam = dreamvm_test_fixtures::fixture_bytes("arith");
    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        zip.start_file(
            "lib/demo-1.0/ebin/arith.beam",
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .expect("start zip entry");
        zip.write_all(beam).expect("write beam bytes");
        zip.finish().expect("finish zip");
    }
    let archive = dreamvm_test::EmbeddedArchive::from_zip_bytes(zip_bytes, "/dreamvm/embedded/otp");

    let vm = Vm::with_embedded_archives([archive]);
    let out = vm
        .call(
            "arith",
            "add",
            &[OwnedTerm::from_i64(19), OwnedTerm::from_i64(23)],
        )
        .expect("stateless Vm::call resolves from EmbeddedArchive");
    assert_eq!(vm.decode::<i64>(&out).unwrap(), 42);

    let live = LiveVm::start(vm).expect("LiveVm::start with EmbeddedArchive");
    let live_sum: i64 = live
        .node()
        .eval_blocking("arith", "add", &[40_i64, 2_i64], Duration::from_secs(5))
        .expect("LiveVm resolves from EmbeddedArchive");
    assert_eq!(live_sum, 42);
}

#[cfg(feature = "embedded-otp")]
#[dreamvm_test::test(embedded_otp)]
fn macro_embedded_otp_runs_hermetically_without_host_otp(vm: &mut Vm) -> Result<(), TestVmError> {
    let sum = vm.eval_erl("lists:sum([10, 14, 18]).")?;
    assert_eq!(vm.decode::<i64>(&sum)?, 42);
    Ok(())
}

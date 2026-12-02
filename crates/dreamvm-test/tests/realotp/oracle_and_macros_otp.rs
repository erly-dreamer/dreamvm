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
    vm.eval_erl_with_timeout("dreamvm_test_sink ! {hello, 42}.", Duration::from_secs(2))?;
    let (tag, n): (Atom, i64) = vm.assert_received();
    assert_eq!((tag.as_str(), n), ("hello", 42));
    Ok(())
}

#[test]
fn compare_with_otp_forwards_embedded_archives_and_applications() {
    use std::io::Write;

    // 1. EmbeddedArchive forwarding: C BEAM must resolve `arith` from the
    //    staged embedded archive, not just from `vm.modules`.
    let beam = dreamvm_test_support::fixtures::fixture_bytes("arith");
    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        zip.start_file(
            "lib/demo-1.0/ebin/arith.beam",
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .expect("start zip entry");
        zip.write_all(beam).expect("write arith.beam");
        zip.finish().expect("finish zip");
    }
    let archive =
        dreamvm_test::EmbeddedArchive::from_zip_bytes(zip_bytes, "/dreamvm/embedded/demo");
    let vm = Vm::with_embedded_archives([archive]);
    let out = match vm.assert_matches_otp(
        "arith",
        "add",
        &[OwnedTerm::from_i64(20), OwnedTerm::from_i64(22)],
    ) {
        Ok(out) => out,
        Err(TestVmError::Oracle(dreamvm_test::OtpOracleError::Toolchain(_))) => {
            eprintln!("SKIP: no OTP toolchain");
            return;
        }
        Err(err) => panic!("compare_with_otp with EmbeddedArchive failed: {err}"),
    };
    assert_eq!(vm.decode::<i64>(&out).unwrap(), 42);

    // 2. library_dirs + start_application forwarding: Elixir's `Enum.sum/1`
    //    and started `:elixir` application must run identically on DREAM and OTP.
    let vm_ex = match Vm::with_elixir() {
        Ok(vm) => vm.start_application("elixir"),
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no Elixir toolchain");
            return;
        }
        Err(err) => panic!("{err}"),
    };
    let ex_out = vm_ex
        .assert_matches_otp(
            "Elixir.Enum",
            "sum",
            &[OwnedTerm::encode(&vec![10_i64, 20, 12]).unwrap()],
        )
        .expect("compare_with_otp forwards Elixir library_dirs and applications");
    assert_eq!(vm_ex.decode::<i64>(&ex_out).unwrap(), 42);

    // 3. `replay()` starts `vm.applications` just like `compare_with_otp`:
    //    `elixir_config:get(docs)` reads the `:elixir` application's ETS table,
    //    so it succeeds only when `start_application("elixir")` actually ran.
    let dir = tempfile::tempdir().expect("tempdir for oracle");
    let oracle_path = dir.path().join("elixir_app_oracle.toml");
    std::fs::write(
        &oracle_path,
        r#"[provenance]
otp_version = "29.1.2"
generated_at = "2026-07-03T00:00:00Z"
xtask_command = "test"

[[entries]]
name = "elixir_app_started"
args = ["docs"]
expected_value = "true"
"#,
    )
    .expect("write elixir oracle");
    dreamvm_test::replay(&vm_ex, "elixir_config", "get", &oracle_path)
        .expect("replay with started elixir application succeeds");
}

#[test]
fn vm_and_live_vm_eval_with_timeout_are_symmetrical_and_handle_huge_deadlines() {
    let vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(err) => panic!("{err}"),
    };

    let sum = vm
        .eval_erl_with_timeout("20 + 22.", Duration::from_secs(5))
        .expect("Vm::eval_erl_with_timeout");
    assert_eq!(vm.decode::<i64>(&sum).unwrap(), 42);

    let max_sum = vm
        .eval_erl_with_timeout("40 + 2.", Duration::MAX)
        .expect("Duration::MAX must not panic in eval_erl_with_timeout");
    assert_eq!(vm.decode::<i64>(&max_sum).unwrap(), 42);

    let zero_err = vm
        .eval_erl_with_timeout("1 + 1.", Duration::ZERO)
        .expect_err("Duration::ZERO must return CallTimeout");
    assert!(matches!(
        zero_err,
        TestVmError::CallTimeout { timeout } if timeout == Duration::ZERO
    ));

    let live = LiveVm::with_otp().expect("LiveVm::with_otp");
    let live_sum = live
        .eval_erl("21 + 21.")
        .expect("LiveVm::eval_erl default timeout");
    assert_eq!(live_sum.decode::<i64>().unwrap(), 42);
}

#[test]
fn compile_erl_cache_respects_staged_modules_and_dynamic_live_loads() {
    let vm_plain = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(err) => panic!("{err}"),
    };
    let mut vm_staged = Vm::with_otp().expect("second Vm::with_otp");
    vm_staged
        .load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
        .expect("stage arith");
    let vm_with_app = Vm::with_otp()
        .expect("third Vm::with_otp")
        .start_application("stdlib");

    // Verify all three VMs compile cleanly and do not alias each other's environments.
    const PT_MOD: &str = "-module(pt_cache_probe).\n-export([v/0]).\nv() -> 1.\n";
    let c1 = vm_plain.compile_erl(PT_MOD).expect("compile plain");
    let c2 = vm_staged.compile_erl(PT_MOD).expect("compile staged");
    let c3 = vm_with_app.compile_erl(PT_MOD).expect("compile with app");
    assert_eq!(c1.module, "pt_cache_probe");
    assert_eq!(c2.module, "pt_cache_probe");
    assert_eq!(c3.module, "pt_cache_probe");
    // Ensure a parse_transform staged dynamically on LiveVm is actually invoked
    // rather than bypassed by a cached compile from a plain Vm.
    let pt_src = "-module(pt_const_override).\n\
                  -export([parse_transform/2]).\n\
                  parse_transform(Forms, _Opts) -> Forms.\n";
    let pt_beam = vm_plain
        .compile_erl(pt_src)
        .expect("compile parse_transform");
    let live = LiveVm::with_otp().expect("LiveVm::with_otp");
    let target = "-module(pt_target_probe).\n\
                  -compile({parse_transform, pt_const_override}).\n\
                  -export([ok/0]).\n\
                  ok() -> ok.\n";
    // Without pt_const_override loaded, compile fails; after dynamic load_beam,
    // compile must run fresh and succeed!
    assert!(live.compile_erl(target, Duration::from_secs(5)).is_err());
    live.load_beam(&pt_beam.bytes)
        .expect("dynamically load parse_transform into LiveVm");
    let compiled = live
        .compile_erl(target, Duration::from_secs(5))
        .expect("LiveVm::compile_erl must observe dynamically loaded parse_transform");
    assert_eq!(compiled.module, "pt_target_probe");
}

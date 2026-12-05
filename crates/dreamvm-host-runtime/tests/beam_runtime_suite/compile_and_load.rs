//! Erlang source compiles and loads through the pinned OTP compiler.

use std::time::Duration;

use dreamvm_host_runtime::{CompileError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

/// `{Location, Module, Description}` for an undefined-function error.
type ErrorInfo = (OwnedTerm, Atom, (Atom, (Atom, i64)));

const TIMEOUT: Duration = Duration::from_secs(30);

fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
        .expect("VM boots with OTP on the code path")
}

#[test]
fn source_compiles_loads_and_runs() {
    let vm = boot();
    let node = vm.node();
    let module = node
        .compile_and_load_blocking(
            "-module(dyn_answer).\n-export([answer/1]).\n\
             %% Warnings do not stop the load.\n\
             answer(X) -> Unused = 1, X * 6.\n",
            TIMEOUT,
        )
        .expect("module loads");
    assert_eq!(module, atom("dyn_answer"));
    let answer: i64 = node
        .eval_blocking("dyn_answer", "answer", [7_i64], TIMEOUT)
        .expect("compiled code runs");
    assert_eq!(answer, 42);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn each_stage_reports_its_own_error() {
    let vm = boot();
    let node = vm.node();

    let scan = node.compile_and_load_blocking("-module(s).\nf() -> \"open.\n", TIMEOUT);
    assert!(matches!(scan, Err(CompileError::Scan { .. })), "{scan:?}");

    let parse = node.compile_and_load_blocking("-module(p).\nf( -> ok.\n", TIMEOUT);
    assert!(
        matches!(parse, Err(CompileError::Parse { .. })),
        "{parse:?}"
    );

    let compile = node
        .compile_and_load_blocking("-module(c).\n-export([f/0]).\nf() -> missing().\n", TIMEOUT);
    let Err(CompileError::Compiler { errors, .. }) = compile else {
        panic!("expected compiler errors, got {compile:?}");
    };
    // This fixture pins the diagnostic category and description; the file and
    // location terms are compiler-reported shapes this suite does not pin.
    // [{File, [{Location, erl_lint, {undefined_function, {missing, 0}}}]}]
    let errors: Vec<(OwnedTerm, Vec<ErrorInfo>)> = errors.decode().expect("error_info shape");
    assert_eq!(errors.len(), 1, "one file group: {errors:?}");
    let (_, infos) = &errors[0];
    assert_eq!(infos.len(), 1, "one diagnostic: {infos:?}");
    assert_eq!(
        (infos[0].1.clone(), infos[0].2.clone()),
        (
            atom("erl_lint"),
            (atom("undefined_function"), (atom("missing"), 0))
        )
    );

    // `on_load` refuses the image, so `erlang:load_module/2` answers
    // `{error, on_load_failure}`:
    let load =
        node.compile_and_load_blocking(include_str!("../../sources/on_load_refused.erl"), TIMEOUT);
    let Err(CompileError::Load { reply }) = load else {
        panic!("expected a load error, got {load:?}");
    };
    let (tag, reason): (Atom, Atom) = reply.decode().expect("load reply shape");
    assert_eq!(
        (tag.as_str(), reason.as_str()),
        ("error", "on_load_failure")
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

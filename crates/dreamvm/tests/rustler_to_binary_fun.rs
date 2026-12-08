//! `Term::to_binary` writes a BEAM closure as `term_to_binary/1` does, from a
//! normal and a dirty NIF, in both VM hosts.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

extern crate dreamvm_rustler_shim as rustler;

use std::time::Duration;

use dreamvm_host_runtime::core_vm::{ExecOutcome, VmIsolate};
use dreamvm_host_runtime::raw_gen_server::EtfTerm;
use dreamvm_host_runtime::{Vm, VmConfig};
use dreamvm_test::toolchain::{OtpInstallation, OtpOraclePool};

#[rustler::nif]
fn serialize<'a>(env: rustler::Env<'a>, term: rustler::Term<'a>) -> rustler::Binary<'a> {
    term.to_binary().release(env)
}

#[rustler::nif(schedule = "DirtyCpu")]
fn serialize_dirty<'a>(env: rustler::Env<'a>, term: rustler::Term<'a>) -> rustler::Binary<'a> {
    term.to_binary().release(env)
}

rustler::init!("to_binary_fun_probe");

/// The closures capture an atom made while the VM runs, a binary, and a closure.
const PROBE: &str = r#"
-module(to_binary_fun_probe).
-on_load(init/0).
-export([check/0, check_without_init/0, serialize/1, serialize_dirty/1]).

init() -> erlang:load_nif("priv/to_binary_fun_probe", 0).

serialize(_) -> erlang:nif_error(nif_not_loaded).
serialize_dirty(_) -> erlang:nif_error(nif_not_loaded).

%% Without an `init` process, a local fun names its serializing caller as creator.
check_without_init() ->
    {pid, Creator} = erlang:fun_info(fun() -> ok end, pid),
    Creator = self(),
    check().

check() ->
    Tag = binary_to_atom(<<"captured_", (integer_to_binary(erlang:unique_integer([positive])))/binary>>),
    Bin = binary:copy(<<"captured">>, 64),
    N = byte_size(Bin),
    Inner = fun(X) -> {Tag, X + N} end,
    Outer = fun(X, Y) -> {Inner(X), Y, Bin} end,
    Term = [Outer, #{inner => Inner}],
    [begin
        Etf = Serialize(Term),
        Etf = term_to_binary(Term),
        Term = [Back | _] = binary_to_term(Etf),
        {{Tag, 42}, y, Bin} = Back(42 - N, y)
     end || Serialize <- [fun to_binary_fun_probe:serialize/1, fun to_binary_fun_probe:serialize_dirty/1]],
    ok.
"#;

fn probe() -> Vec<u8> {
    OtpOraclePool::global()
        .expect("pinned OTP toolchain")
        .compile_erl(PROBE, Duration::from_secs(15))
        .expect("the probe compiles")
        .bytes
}

#[test]
fn a_closure_serialized_in_a_vm_round_trips() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .start_application("kernel"),
    )
    .expect("VM boots");
    vm.node()
        .load_beam_bytes_blocking(&probe())
        .expect("probe loads");
    let answer: erly_symbols::Atom = vm
        .node()
        .eval_blocking(
            "to_binary_fun_probe",
            "check",
            [0_i64; 0],
            Duration::from_secs(10),
        )
        .expect("the closures round-trip");
    assert_eq!(answer.as_str(), "ok");
    let _ = vm.stop_blocking();
}

#[test]
fn a_closure_serialized_in_an_isolate_round_trips() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(dreamvm_core_code::CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin dirs"),
    ));
    vm.enable_real_time_clock();
    vm.load_bytes(&probe(), "to_binary_fun_probe.beam")
        .expect("probe loads");
    let ok = EtfTerm::Atom(erly_symbols::Atom::known("ok"));
    for function in ["check_without_init", "check"] {
        if function == "check" {
            vm.ensure_kernel_io().expect("kernel I/O starts");
        }
        let answer = vm.run_scheduled_etf("to_binary_fun_probe", function, &[]);
        assert!(
            matches!(&answer, Ok(ExecOutcome::Value(value)) if *value == ok),
            "{function}: {answer:?}"
        );
    }
    let _ = vm.stop();
}

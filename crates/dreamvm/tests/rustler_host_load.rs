//! Loading a Rustler wrapper module from the host runs its load callback once,
//! from the wrapper's own `erlang:load_nif/2`, as OTP does.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

extern crate dreamvm_rustler_shim as rustler;

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};

static LOADS: AtomicUsize = AtomicUsize::new(0);

#[rustler::nif]
fn counted_load_double(x: i64) -> i64 {
    x * 2
}

fn count_load(_env: rustler::Env<'_>, _info: rustler::Term<'_>) -> bool {
    LOADS.fetch_add(1, Ordering::SeqCst);
    true
}

rustler::init!("counted_load_mod", load = count_load);

const WRAPPER: &str = r#"
-module(counted_load_mod).
-on_load(init/0).
-export([counted_load_double/1]).

init() ->
    erlang:load_nif("priv/counted_load_mod", 0).

counted_load_double(_X) ->
    erlang:nif_error(nif_not_loaded).
"#;

#[test]
fn host_load_runs_a_rustler_load_callback_once() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("counted_load_mod.erl");
    std::fs::write(&source, WRAPPER).expect("write wrapper");
    let mut erlc = Command::new(otp.executable("erlc").expect("erlc path"));
    erlc.arg("-o").arg(dir.path()).arg(&source);
    let out = output_bounded(&mut erlc, Duration::from_secs(10));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wrapper = std::fs::read(dir.path().join("counted_load_mod.beam")).expect("read beam");

    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node();
    assert_eq!(
        node.load_beam_bytes_blocking(&wrapper)
            .expect("wrapper loads"),
        atom("counted_load_mod")
    );
    let doubled: i64 = node
        .eval_blocking(
            "counted_load_mod",
            "counted_load_double",
            [21_i64],
            Duration::from_secs(5),
        )
        .expect("the NIF answers");
    assert_eq!(doubled, 42);
    assert_eq!(
        LOADS.load(Ordering::SeqCst),
        1,
        "the load callback ran once"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

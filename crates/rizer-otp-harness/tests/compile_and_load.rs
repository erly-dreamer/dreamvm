//! Real-OTP integration test for `OtpFixture::compile_and_load`.
//!
//! Self-skips via `OtpFixture::start` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p rizer-otp-harness --test compile_and_load
//!
//! `compile_and_load` returning `Ok(atom)` proves OTP accepted the
//! `.beam` via `code:load_binary/3` and reported
//! `{module, Module}`. That is the load-bearing assertion; the
//! consumer's own tests are responsible for calling the loaded
//! module's functions.

use rizer_otp_harness::{CompileAndLoadError, OtpFixture, OtpNodeSpec};

const GOOD_SOURCE: &str = "\
-module(rizer_harness_compile_test).
-export([greet/0]).

greet() ->
    hello.
";

#[test]
fn compile_and_load_returns_module_atom_on_success() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("compileandloadtest")) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let module = fixture
        .compile_and_load(GOOD_SOURCE)
        .expect("compile_and_load round trip");
    assert_eq!(module.as_bytes(), b"rizer_harness_compile_test");
}

#[test]
fn compile_and_load_rejects_no_module_attribute() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("compileandloadtest2")) {
        Some(f) => f,
        None => return,
    };
    let result = fixture.compile_and_load("-export([f/0]).\nf() -> ok.\n");
    match result {
        Err(CompileAndLoadError::NoModuleAttribute) => {}
        other => panic!("expected NoModuleAttribute, got {other:?}"),
    }
}

#[test]
fn compile_and_load_surfaces_erlc_error() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("compileandloadtest3")) {
        Some(f) => f,
        None => return,
    };
    // Syntax error: missing closing paren on f's clause head.
    let bad = "-module(rizer_harness_bad).\n-export([f/0]).\nf( -> ok.\n";
    let result = fixture.compile_and_load(bad);
    match result {
        Err(CompileAndLoadError::ErlcExit { exit, stderr }) => {
            assert_ne!(exit, Some(0));
            assert!(!stderr.is_empty(), "expected erlc stderr in error");
        }
        other => panic!("expected ErlcExit, got {other:?}"),
    }
}

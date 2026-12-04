//! Real-OTP integration test for `OtpFixture::compile_and_load`.
//!
//! Self-skips via `OtpFixture::start` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test compile_and_load
//!
//! `compile_and_load` returning `Ok(atom)` reflects the harness's reply
//! check, which accepts any `{module, _}` tuple and cannot by itself name
//! the module that loaded; the `greet/0` call in the success test is the
//! evidence that the staged module loaded and answers.

#![cfg(feature = "otp-harness")]

mod support;

use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{CompileAndLoadError, OtpFixture, OtpNodeSpec};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_symbols::Atom;

const GOOD_SOURCE: &str = "\
-module(erly_harness_compile_test).
-export([greet/0]).

greet() ->
    hello.
";

const TIMEOUT: Duration = Duration::from_secs(10);

/// One bounded RPC to the fixture peer calling `Module:greet/0`.
fn rpc_greet(fixture: &OtpFixture, module: &str) -> Term {
    let identity = fixture.local_identity("compile_load_probe");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = erly_dist::blocking::connect(&identity, &peer, fixture.cookie(), &opts)
        .expect("dist connect for the greet probe");
    let caller = LocalCaller::try_from(&identity).expect("nonzero creation from local_identity");
    let mut rpc = Rpc::new(caller, false);

    let module_atom = Atom::from_utf8(module.as_bytes()).expect("valid module atom");
    let (pending_id, msg) = rpc.call(module_atom, Atom::known("greet"), Term::Nil);
    conn.send(msg).expect("send the greet RPC");

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        assert!(now < deadline, "greet RPC timed out");
        let remaining = deadline.saturating_duration_since(now);
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
            .expect("greet RPC poll");
        for ev in events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return reply,
            Status::Pending => continue,
            Status::Unknown => panic!("connection dropped before the greet reply"),
        }
    }
}

#[test]
fn compile_and_load_returns_module_atom_on_success() {
    let Some(fixture) = support::started_or_skip(
        OtpFixture::start(&OtpNodeSpec::new("compileandloadtest")),
        "compile_and_load",
    ) else {
        return;
    };

    let module = fixture
        .compile_and_load(GOOD_SOURCE)
        .expect("compile_and_load round trip");
    assert_eq!(module.as_bytes(), b"erly_harness_compile_test");
    // The reply check accepts any `{module, _}` tuple, so the returned atom
    // alone cannot prove the staged module loaded; its export must answer.
    let reply = rpc_greet(&fixture, "erly_harness_compile_test");
    assert_eq!(
        reply,
        Term::Atom(Atom::from_utf8(b"hello").expect("valid atom")),
        "the loaded module's greet/0 must answer hello"
    );
}

#[test]
fn compile_and_load_rejects_no_module_attribute() {
    // The helper's local pre-parse rejects a module-less source before any
    // OTP I/O; the started fixture exists only because the helper hangs off
    // one. The parser's own unit test in otp_harness covers the rejection
    // without a toolchain.
    let Some(fixture) = support::started_or_skip(
        OtpFixture::start(&OtpNodeSpec::new("compileandloadtest2")),
        "compile_and_load",
    ) else {
        return;
    };
    let result = fixture.compile_and_load("-export([f/0]).\nf() -> ok.\n");
    match result {
        Err(CompileAndLoadError::NoModuleAttribute) => {}
        other => panic!("expected NoModuleAttribute, got {other:?}"),
    }
}

#[test]
fn compile_and_load_surfaces_erlc_error() {
    let Some(fixture) = support::started_or_skip(
        OtpFixture::start(&OtpNodeSpec::new("compileandloadtest3")),
        "compile_and_load",
    ) else {
        return;
    };
    // Syntax error: missing closing paren on f's clause head.
    let bad = "-module(erly_harness_bad).\n-export([f/0]).\nf( -> ok.\n";
    let result = fixture.compile_and_load(bad);
    match result {
        Err(CompileAndLoadError::ErlcExit { exit, stderr }) => {
            assert_ne!(exit, Some(0));
            // The failure must be the source's syntax error reaching erlc,
            // not some unrelated compiler or spawn problem.
            assert!(
                stderr.contains("syntax error"),
                "erlc diagnostic should name the syntax error: {stderr}"
            );
        }
        other => panic!("expected ErlcExit, got {other:?}"),
    }
}

/// Chained calls against the same fixture must all succeed without
/// hitting the fresh-connection NodeDown race. Each invocation opens
/// its own dist connection via a unique per-attempt local short name;
/// the helper retries internally under a 20s overall budget.
///
/// Regression for the flakiness surfaced when the erly-code real-OTP
/// test exercised compile_and_load three times in succession against
/// one fixture and intermittently failed with `CompileAndLoadError::Rpc`.
/// If this test starts to flake, the harness retry budget probably
/// needs widening (or the underlying race needs a different fix).
#[test]
fn compile_and_load_chained_calls_share_fixture() {
    let Some(fixture) = support::started_or_skip(
        OtpFixture::start(&OtpNodeSpec::new("compileandloadtest_chained")),
        "compile_and_load",
    ) else {
        return;
    };

    for n in 0..5 {
        let module_name = format!("erly_harness_chained_{n}");
        let source = format!("-module({module_name}).\n-export([n/0]).\nn() -> {n}.\n");
        let loaded = fixture
            .compile_and_load(&source)
            .unwrap_or_else(|e| panic!("chained call {n} failed: {e:?}"));
        assert_eq!(loaded.as_bytes(), module_name.as_bytes());
    }
}

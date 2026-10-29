#![cfg(feature = "beam")]

//! The original receive candidate survives its required self-signal prefix.
//!
//! OTP authority: erl_bif_info.c::pi_maybe_flush_signals uses the FROM_ID
//! flush before observing self; erl_proc_sig_queue.c retains that flush across
//! yields without consuming the message held by the receive instruction.

#[test]
fn self_exit_flush_preserves_original_receive_candidate() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    otp.require_canonical_beam().expect("the oracle is C BEAM");
    let directory = dreamvm_test_fixtures::fixture_path("receive_self_exit_probe")
        .parent()
        .unwrap()
        .to_path_buf();
    let eval = format!(
        r#"{{module,receive_self_exit_probe}} = code:load_abs("{}/receive_self_exit_probe"), {{module,receive_self_signal_driver}} = code:load_abs("{}/receive_self_signal_driver"), ok = receive_self_signal_driver:run(), io:format("SELF_SIGNAL_PASS~n"), halt(0)."#,
        directory.display(),
        directory.display(),
    );
    let output = std::process::Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(otp.executable("erl").expect("pinned erl executable"))
        .args(["-noshell", "+S", "1:1", "-eval", &eval])
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .output()
        .expect("run pinned receive/self-signal oracle");
    assert!(
        output.status.success(),
        "oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"SELF_SIGNAL_PASS\n");

    let mut harness = dreamvm_test_harness::Harness::new();
    harness.load_fixture("receive_self_exit_probe").unwrap();
    harness.load_fixture("receive_self_signal_driver").unwrap();
    let result = harness.run_scheduled_etf("receive_self_signal_driver", "run", &[]);
    assert_eq!(
        dreamvm_etf::owned_to_etf(result.expect_ok()).unwrap(),
        erly_etf::Term::Atom(erly_symbols::Atom::known("ok"))
    );
}

//! Unsettled local monitor publication agrees with the pinned OTP scheduler.

#[test]
fn local_monitor_publication_matches_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    otp.require_canonical_beam().expect("the oracle is C BEAM");
    let fixture = dreamvm_test_fixtures::fixture_path("monitor_publication");
    let directory = fixture.parent().unwrap();
    for schedulers in ["1:1", "2:2"] {
        let eval = format!(
            r#"{{module,monitor_publication}} = code:load_abs("{}/monitor_publication"), ok = monitor_publication:run(), io:format("MONITOR_PUBLICATION_PASS~n"), halt()."#,
            directory.display(),
        );
        let output = std::process::Command::new("timeout")
            .args(["--kill-after=5s", "30s"])
            .arg(otp.executable("erl").expect("pinned erl executable"))
            .args(["-noshell", "+S", schedulers, "-eval", &eval])
            .env_remove("ERL_AFLAGS")
            .env_remove("ERL_FLAGS")
            .env("ERL_CRASH_DUMP", "/dev/null")
            .output()
            .expect("run pinned monitor publication oracle");
        assert!(
            output.status.success(),
            "oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"MONITOR_PUBLICATION_PASS\n");
        let mut harness = dreamvm_test_harness::Harness::new();
        harness.load_fixture("monitor_publication").unwrap();
        let result = harness.run_scheduled_etf("monitor_publication", "run", &[]);
        let result = dreamvm_etf::owned_to_etf(result.expect_ok()).unwrap();
        assert_eq!(
            result,
            erly_etf::Term::Atom(erly_symbols::Atom::known("ok"))
        );
    }
}

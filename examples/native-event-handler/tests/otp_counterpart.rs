use std::process::{Command, Output};

const EXPECTED: &[&str] = &[
    "event state: same_pid=true count=1",
    "normal removal: true",
    "callback error: handler_removed=true manager_alive=true",
];
fn observations(output: &Output) -> Vec<String> {
    assert!(
        output.status.success(),
        "consumer failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| EXPECTED.iter().any(|expected| line == expected))
        .map(str::to_owned)
        .collect()
}

#[test]
fn rust_callbacks_match_stock_otp_event_handler_ownership() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().unwrap();
    let ebin = tempfile::tempdir().unwrap();
    std::fs::write(
        ebin.path().join("native_event_handler.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("native_event_handler"),
    )
    .unwrap();
    let stock = Command::new("timeout")
        .arg("15s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-noinput", "-pa"])
        .arg(ebin.path())
        .args(["-eval", "ok=native_event_handler:run(),halt(0)."])
        .output()
        .unwrap();
    assert_eq!(observations(&stock), EXPECTED);

    // The stock handler fixture is never on DREAM's code path. Every handler
    // callback must enter the linked Rust implementation, not a BEAM fallback.
    let native = Command::new("timeout")
        .arg("60s")
        .arg(env!("CARGO_BIN_EXE_dreamvm-native-event-handler-example"))
        .env("DREAMVM_OTP_ROOT", otp.root())
        .output()
        .unwrap();
    assert_eq!(observations(&native), EXPECTED);
    assert!(
        String::from_utf8_lossy(&native.stdout)
            .lines()
            .any(|line| line == "shutdown: Drained")
    );
}

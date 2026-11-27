use std::{path::Path, process::Command};

#[test]
fn gleam_service_state_and_application_shutdown_match_otp() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().unwrap();
    let ebin = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/otp/gleam_counter_otp.erl");
    let compiled = Command::new("timeout")
        .arg("15s")
        .arg(otp.executable("erlc").unwrap())
        .args(["+deterministic", "-Werror", "-o"])
        .arg(ebin.path())
        .arg(source)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let stock = Command::new("timeout").arg("15s")
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2", "-noshell", "-noinput", "-pa"])
        .arg(ebin.path()).arg("-pa").arg(Path::new(env!("OUT_DIR")).join("gleam_counter/ebin"))
        .arg("-pa").arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("gleam/build/dev/erlang/gleam_service/ebin"))
        .args(["-eval", "application:set_env(gleam_counter,backend,otp), {true,5,12,true}=gleam_service:run(), io:format(\"GLEAM=true,5,12,true~n\"),halt(0)."])
        .output().unwrap();
    assert!(
        stock.status.success(),
        "stock: {}{}",
        String::from_utf8_lossy(&stock.stdout),
        String::from_utf8_lossy(&stock.stderr)
    );
    assert!(
        String::from_utf8_lossy(&stock.stdout)
            .lines()
            .any(|line| line == "GLEAM=true,5,12,true")
    );
    let native = Command::new("timeout")
        .arg("60s")
        .arg(env!("CARGO_BIN_EXE_dreamvm-gleam-service-example"))
        .env("DREAMVM_OTP_ROOT", otp.root())
        .output()
        .unwrap();
    assert!(
        native.status.success(),
        "DREAM: {}{}",
        String::from_utf8_lossy(&native.stdout),
        String::from_utf8_lossy(&native.stderr)
    );
    let output = String::from_utf8_lossy(&native.stdout);
    for expected in [
        "same service: true",
        "counts: 5, 12",
        "application stopped: true",
        "Rust state drops: 1",
    ] {
        assert!(
            output.lines().any(|line| line == expected),
            "missing {expected}: {output}"
        );
    }
}

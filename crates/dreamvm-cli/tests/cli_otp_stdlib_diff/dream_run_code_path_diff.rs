//! Pinned-OTP differential: `dreamvm run --pa`/`--pz` directories reach OTP's
//! code server, so an entry module that calls a module found only there
//! autoloads it through `error_handler:undefined_function/3`, as under
//! `erl -pa`/`-pz`.
//!
//! `dreamvm run --pa A --pa B` gives `A` precedence, as its help states; OTP's
//! `erl` reaches the same path with `-pa B -pa A` (the last `-pa` directory it
//! is given comes first).

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

#[allow(unused_imports)]
use crate::support;

/// One leg's bound. Each leg runs well under a second in a debug build on a
/// loaded host; the four legs stay under the 180-second nextest cap, so a hung
/// leg is named by its own deadline.
const WALL: Duration = Duration::from_secs(30);

/// Calls `jit_callext_b` from `jit_callext_a`, and reports which copy of
/// `jit_callext_b` the code server loaded.
const PROBE: &str = r#"-module(run_code_path_probe).
-export([run/0]).

run() ->
    {jit_callext_a:run(1000, 0), filename:basename(filename:dirname(code:which(jit_callext_b)))}.
"#;

fn stage(directory: &Path, otp: &OtpInstallation) {
    std::fs::create_dir_all(directory).expect("create code path directory");
    for module in ["jit_callext_a", "jit_callext_b"] {
        std::fs::write(
            directory.join(format!("{module}.beam")),
            dreamvm_test_support::fixtures::fixture_bytes(module),
        )
        .expect("stage cross-module fixture");
    }
    support::erlc(
        &otp.executable("erlc").expect("pinned erlc"),
        directory,
        &[("run_code_path_probe", PROBE)],
    );
}

fn stdout_of(mut command: Command) -> String {
    let output = support::output_bounded(command.env("RUST_LOG", "off"), WALL);
    assert!(
        output.status.success(),
        "{command:?} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn otp_probe(otp: &OtpInstallation, flags: &[&str], cwd: &Path) -> String {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .current_dir(cwd)
        .args(["-noshell", "-boot", "no_dot_erlang"])
        .args(flags)
        .args([
            "-eval",
            "io:format(\"~p~n\", [run_code_path_probe:run()]), halt().",
        ]);
    stdout_of(command)
}

fn dream_probe(otp: &OtpInstallation, flags: &[&str], cwd: &Path) -> String {
    let mut command = Command::new(support::dream_bin());
    command
        .current_dir(cwd)
        .arg("run")
        .args(flags)
        .args(["run_code_path_probe", "run_code_path_probe:run/0"])
        .env("DREAMVM_OTP_ROOT", otp.root());
    stdout_of(command)
}

#[test]
fn run_code_path_reaches_the_code_server_like_erl() {
    let Some(otp) = support::canonical_otp() else {
        panic!("the pinned OTP is required: run `mise install`");
    };
    let root = support::tempdir("run-code-path");
    stage(&root.join("first"), &otp);
    stage(&root.join("second"), &otp);

    let expected = otp_probe(&otp, &["-pa", "second", "-pa", "first"], &root);
    assert_eq!(expected, "{500500,\"first\"}", "pinned OTP probe");
    assert_eq!(
        dream_probe(&otp, &["--pa", "first", "--pa", "second"], &root),
        expected,
        "--pa directories, the first one given first"
    );

    let expected = otp_probe(&otp, &["-pz", "second"], &root);
    assert_eq!(expected, "{500500,\"second\"}", "pinned OTP probe");
    assert_eq!(
        dream_probe(&otp, &["--pz", "second"], &root),
        expected,
        "a --pz directory"
    );
}

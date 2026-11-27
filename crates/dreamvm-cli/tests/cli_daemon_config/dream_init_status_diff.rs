//! `init:get_status/0` while startup flags run, against pinned OTP 29.0.5.
//!
//! OTP's init process evaluates `-eval`, `-s`, `-run` and an escript's main
//! inside the boot process, so the internal status is still `starting` while
//! user code runs and only becomes `started` once that process has finished.
//! The provided status (`init:script_id`-style progress) is already `started`
//! because the boot script completed. Code that polls `init:get_status/0`
//! from a startup flag must see the same pair as on C BEAM.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{dream_bin, otp_root, tempdir};

const STATUS_MODULE: &str = "-module(status_probe).\n\
    -export([main/0]).\n\
    main() -> io:format(\"STATUS=~p~n\", [init:get_status()]).\n";

const STATUS_ESCRIPT: &str = "#!/usr/bin/env escript\n\
    main(_) -> io:format(\"STATUS=~p~n\", [init:get_status()]).\n";

fn status_line(output: &std::process::Output, who: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{who} failed; status={:?} stdout={stdout} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        .find(|line| line.starts_with("STATUS="))
        .unwrap_or_else(|| panic!("{who} printed no STATUS= line; got {stdout:?}"))
        .to_string()
}

fn dream_erl(otp_root: &Path) -> Command {
    let mut command = Command::new(dream_bin());
    command
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .arg("erl");
    command
}

fn otp_erl(otp_root: &Path) -> Command {
    Command::new(otp_root.join("bin/erl"))
}

#[test]
fn startup_flags_see_the_same_init_status_as_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let work = tempdir("init-status");
    let erlc = otp_root.join("bin/erlc");
    support::erlc(&erlc, &work, &[("status_probe", STATUS_MODULE)]);
    let escript = work.join("status.escript");
    std::fs::write(&escript, STATUS_ESCRIPT).expect("write escript");

    let eval = [
        "-noshell",
        "-eval",
        "io:format(\"STATUS=~p~n\", [init:get_status()]), halt().",
    ];
    let run_s = [
        "-noshell",
        "-pa",
        work.to_str().expect("utf8 dir"),
        "-s",
        "status_probe",
        "main",
        "-s",
        "init",
        "stop",
    ];

    for (label, args) in [("-eval", &eval[..]), ("-s", &run_s[..])] {
        let otp = status_line(
            &otp_erl(&otp_root).args(args).output().expect("run OTP"),
            "OTP",
        );
        let dream = status_line(
            &dream_erl(&otp_root).args(args).output().expect("run DREAM"),
            "DREAM",
        );
        assert_eq!(dream, otp, "init:get_status/0 under {label}");
    }

    let otp = status_line(
        &Command::new(otp_root.join("bin/escript"))
            .arg(&escript)
            .output()
            .expect("run OTP escript"),
        "OTP escript",
    );
    let dream = status_line(
        &Command::new(dream_bin())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .arg("escript")
            .arg(&escript)
            .output()
            .expect("run DREAM escript"),
        "DREAM escript",
    );
    assert_eq!(dream, otp, "init:get_status/0 under escript");
}

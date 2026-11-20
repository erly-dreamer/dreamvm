//! Differential: the `access` field of `file:read_file_info/1`, DREAM vs the
//! pinned OTP.
//!
//! OTP's `efile_read_info` (`erts/emulator/nifs/unix/unix_prim_file.c`) asks
//! `access(2)` whether the caller may read and write the path; it does not
//! read the owner bits of the mode. A file the caller cannot write therefore
//! reports `read` even when its owner may write it.

#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use support::{dream_bin, otp_root, tempdir};

#[test]
fn read_file_info_access_matches_pinned_otp() {
    let Some(otp) = otp_root() else { return };
    let dir = tempdir("file-info-access");
    for (name, mode) in [
        ("ro", 0o444),
        ("rw", 0o644),
        ("wo", 0o222),
        ("none", 0o000),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, b"x").expect("write probe file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("chmod probe file");
    }
    let expr = "Dir = os:getenv(\"PROBE_DIR\"), \
        io:format(\"~w~n\", [[{F, element(4, element(2, file:read_file_info(filename:join(Dir, F))))} \
                            || F <- [\"ro\", \"rw\", \"wo\", \"none\", \".\"]]]), \
        halt().";
    let run = |dream: bool| {
        let mut command = if dream {
            let mut c = Command::new(dream_bin());
            c.arg("erl");
            c
        } else {
            Command::new(otp.join("bin/erl"))
        };
        let output = command
            .args(["-noshell", "-eval", expr])
            .env("PROBE_DIR", &*dir)
            .env("DREAM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .output()
            .expect("run file_info probe");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let oracle = run(false);
    assert!(oracle.contains("{[114,111],read}"), "OTP oracle: {oracle}");
    assert_eq!(run(true), oracle);
}

//! Differential check of the `%%!` VM-option line of an escript against OTP.
//!
//! The pinned launcher (`erts/etc/common/escript.c`) reads the second or third
//! line with `fgets` into a 1,024-byte buffer and matches the `%%!` prefix on
//! raw bytes. Both cases below depend on that boundary: a non-UTF-8 comment
//! must not hide the metadata line, and a comment longer than the buffer
//! pushes the metadata line out of range.

mod support;

use support::{executable_tempfile, otp_root};

use std::process::Command;

const MAIN: &[u8] =
    b"main(_) ->\n    io:format(\"~p~n\", [os:getenv(\"ESCRIPT_META_PROBE\")]),\n    halt(0).\n";

fn run(
    bin: &std::path::Path,
    prefix: &[&str],
    script: &std::path::Path,
    root: &std::path::Path,
) -> String {
    let out = Command::new(bin)
        .args(prefix)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn escript");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .rfind(|line| line.starts_with('"') || *line == "false")
        .unwrap_or("<no output>")
        .to_owned()
}

fn check(label: &str, header: &[u8], expected: &str) {
    let Some(root) = otp_root() else {
        return;
    };
    let mut body = b"#!/usr/bin/env escript\n".to_vec();
    body.extend_from_slice(header);
    body.extend_from_slice(MAIN);
    let script = executable_tempfile(&format!("escript-meta-{label}"), ".escript", body);
    let otp = run(&support::tool_bin(&root, "escript"), &[], &script, &root);
    assert_eq!(otp, expected, "sanity: pinned OTP behaviour for {label}");
    let dream = run(&support::dream_bin(), &["escript"], &script, &root);
    assert_eq!(dream, otp, "DREAM diverged from OTP for {label}");
}

#[test]
fn metadata_line_after_a_non_utf8_comment_is_honoured() {
    check(
        "latin1",
        b"%% caf\xe9\n%%! -env ESCRIPT_META_PROBE yes\n",
        "\"yes\"",
    );
}

#[test]
fn metadata_line_beyond_the_read_boundary_is_ignored() {
    let mut header = b"%% ".to_vec();
    header.extend(std::iter::repeat_n(b'x', 1100));
    header.extend_from_slice(b"\n%%! -env ESCRIPT_META_PROBE yes\n");
    check("long-comment", &header, "false");
}

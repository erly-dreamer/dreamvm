//! Differential coverage of the modern `socket` SCTP *capability shape* vs
//! OTP 29.0.1.
//!
//! OTP's answers are an esock NIF build capability, not a version-only
//! contract: OTP 29.0.1 reports `true` when built with `HAVE_SCTP` and `false`
//! otherwise. Pinning the OTP version therefore does not pin this answer.
//! DREAM must report `false` until its native socket host actually implements
//! SCTP. This probe requires OTP's two public queries to agree, locks exact
//! parity on an OTP build without SCTP, and records the known implementation
//! gap without making DREAM advertise support it does not have when OTP was
//! built with SCTP.
//!
//! What still genuinely diverges is *actual* SCTP socket support, tracked as a
//! scoped follow-on, not asserted here: OTP opens a raw kernel SCTP seqpacket
//! socket for `socket:open(inet, seqpacket, sctp)` (`{ok, _}`) where DREAM has
//! no `seqpacket` socket type, and `gen_sctp:open/1` returns `eprotonosupport`
//! on OTP vs `eafnosupport` on DREAM. Both need real SCTP support (a new socket
//! type plus SCTP protocol semantics). An SCTP-enabled OTP build also exposes
//! that same missing implementation through the capability answers.
//!
//! BEAM-compat (ADR 0008): OTP 29.0.1 runs live as the oracle on the same
//! kernel. Host-build capability is classified explicitly rather than mistaken
//! for an OTP-version semantic or normalized away.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// Prints the modern-`socket` SCTP capability answers as `<tag>|<term>` lines.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Sup = socket:supports(),
    io:format("supports_sctp|~0p~n", [proplists:get_value(sctp, Sup)]),
    io:format("is_supported_sctp|~0p~n", [socket:is_supported(sctp)]),
    halt(0).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("socket-sctp-caps", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn socket-sctp-caps driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// The modern `socket` SCTP queries agree within each runtime and never make
/// DREAM advertise its currently missing backend. An OTP build without SCTP
/// must match DREAM exactly; an SCTP-enabled OTP build exercises the documented
/// implementation gap while DREAM continues to answer truthfully.
#[test]
fn dream_socket_sctp_caps_are_truthful_for_each_runtime() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let otp_has_sctp = match otp_lines.as_slice() {
        [supports, is_supported]
            if supports == "supports_sctp|false" && is_supported == "is_supported_sctp|false" =>
        {
            false
        }
        [supports, is_supported]
            if supports == "supports_sctp|true" && is_supported == "is_supported_sctp|true" =>
        {
            true
        }
        _ => panic!(
            "sanity: OTP 29.0.1 SCTP capability queries must return one coherent \
             boolean pair; output:\n{}",
            otp_lines.join("\n")
        ),
    };

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines,
        ["supports_sctp|false", "is_supported_sctp|false"],
        "DREAM must not advertise SCTP before its native socket host implements it"
    );
    if !otp_has_sctp {
        assert_eq!(
            dream_lines, otp_lines,
            "DREAM SCTP capability answers diverged from an OTP build without SCTP"
        );
    }
}

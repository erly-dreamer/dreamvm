//! Differential coverage of the modern `socket` SCTP *capability shape* vs
//! OTP 29.0.1.
//!
//! The parity register recorded SCTP as "deferred until the reference build
//! gains SCTP" and claimed the trigger had fired -- that the rebuilt pinned NIF
//! now reports `sctp` and a capability-shape differential already failed on this
//! host. Re-verified against the actual pinned OTP: it does *not*. The esock NIF
//! in the pinned 29.0.1 was not compiled with SCTP support (the runtime kernel
//! `sctp` module being loaded does not change the NIF's compile-time
//! capability), so `socket:supports()` reports `{sctp, false}` and
//! `socket:is_supported(sctp)` is `false` -- exactly what DREAM's native host
//! reports. This differential locks that agreement so a future accidental flip
//! (on either side) fails loudly.
//!
//! What still genuinely diverges is *actual* SCTP socket support, tracked as a
//! scoped follow-on, not asserted here: OTP opens a raw kernel SCTP seqpacket
//! socket for `socket:open(inet, seqpacket, sctp)` (`{ok, _}`) where DREAM has
//! no `seqpacket` socket type, and `gen_sctp:open/1` returns `eprotonosupport`
//! on OTP vs `eafnosupport` on DREAM. Both need real SCTP support (a new socket
//! type plus SCTP protocol semantics); the capability *shape* above is already
//! parity.
//!
//! BEAM-compat (ADR 0008): OTP 29.0.1 runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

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

/// The modern `socket` SCTP capability shape matches OTP 29.0.1: both report
/// `{sctp, false}` from `socket:supports()` and `false` from
/// `socket:is_supported(sctp)`. A divergence means one side started advertising
/// SCTP the other does not back (the exact silent-divergence the register was
/// worried about, now proven parity).
#[test]
fn dream_socket_sctp_caps_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        2,
        "sanity: OTP 29.0.1 socket-sctp-caps driver emitted {} lines (want 2) -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );
    // Guard the premise: this lock is only meaningful while the pinned OTP does
    // not advertise SCTP. If the reference build gains SCTP support, this fires
    // and the SCTP work becomes an ADDRESS item rather than a matched shape.
    assert!(
        otp_lines.contains(&"supports_sctp|false".to_string()),
        "pinned OTP now advertises socket SCTP support -- the SCTP capability is \
         no longer a matched shape and needs real implementation; output:\n{}",
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM modern socket SCTP capability shape diverged from OTP 29.0.1"
    );
}

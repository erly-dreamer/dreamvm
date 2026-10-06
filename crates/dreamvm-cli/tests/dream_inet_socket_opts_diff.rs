//! Differential sweep of `inet:getopts` / `inet:setopts` kernel-option reads vs
//! OTP 29.0.5, across connected-TCP, TCP-listen, and UDP sockets.
//!
//! A prior `gen_tcp`/`inet` lane fixed `{packet,N}` send-framing, `inet:getstat`,
//! and open-option inheritance, and filed three lower-yield residuals (backlog
//! "inet getopts/setopts residuals on listen sockets + buffer sizes"):
//!
//!   1. Listen-socket `SO_*` reads returned DREAM's cached defaults, not the
//!      live kernel values (listeners had no fd plumbed into `getopts`).
//!   2. `getopts([buffer|recbuf|sndbuf])` returned hardcoded defaults
//!      (1460 / 4096) instead of the live OS-negotiated sizes, on listen and UDP
//!      sockets and for `buffer` everywhere.
//!   3. `getopts([priority])` / `getopts([tos])` dropped the key, and unknown
//!      `setopts` entries were silently accepted (`ok`) instead of OTP's
//!      `{error, einval}`.
//!
//! The fix routes the buffer/`SO_*` reads through a live `getsockopt` on the
//! `std::net`/socket2 handle for *all three* socket kinds (a sync syscall, used
//! directly per the resilience doc, with no `Handle::block_on` in a BIF body),
//! models `buffer` per the inet driver (default 9216; `recbuf` bumps it when
//! buffer was not set explicitly), verifies `priority` and `tos` against the
//! live host descriptor, and validates the `setopts` name set against OTP's
//! `type_opt` table. A genuinely unknown option rejects with `einval` while
//! unmodelled-but-valid options still pass.
//!
//! BEAM-compat (ADR 0008): both VMs run on the SAME kernel in this test, so the
//! kernel-adjusted values (Linux doubles `SO_RCVBUF`/`SO_SNDBUF`) MUST match
//! byte-for-byte; a divergence means DREAM read a cached default instead of the
//! live socket option. OTP runs live as the oracle so a baseline drift fails
//! loudly.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

// Both escript engines execute the same committed pinned-OTP driver bytes.
// Source compilation has its own dream_escript_run differential.

/// Wrap the committed BEAM driver in the standard executable escript header.
fn write_driver() -> TempFile {
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_fixtures::fixture_bytes(
        "dream_inet_socket_opts_probe",
    ));
    executable_tempfile("inet-sockopts", ".escript", bytes)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn inet socket-opts driver");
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

/// The `inet:getopts`/`setopts` kernel-option surface produces byte-identical
/// results on DREAM (`dreamvm escript`) and OTP 29.0.5 (`escript`) across
/// connected-TCP, TCP-listen, and UDP sockets. Both VMs share the kernel, so the
/// OS-adjusted buffer sizes must agree exactly.
#[test]
fn dream_inet_socket_opts_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 20,
        "sanity: OTP 29.0.5 socket-opts driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet socket-option reads diverged from OTP 29.0.5 \
         (a divergence routes into the DREAM inet BIF layer: a cached default \
         instead of a live getsockopt, or a dropped/mis-validated option)"
    );
}

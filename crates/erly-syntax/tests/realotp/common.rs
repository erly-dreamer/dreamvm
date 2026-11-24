//! Shared OTP-toolchain helpers for `erly-erl-ast` integration tests.
//!
//! Used by `round_trip_realotp.rs` and `proptest_round_trip.rs` so both
//! suites route escript invocations through the same `ERLY_OTP_VERSION`-
//! aware command builder.  Without this, `proptest_round_trip` would
//! silently run against ambient escript instead of the pinned OTP row
//! in a multi-OTP CI matrix.

use std::process::Command;

/// Build a `Command` for `program` (e.g. `"escript"`) that respects the
/// `ERLY_OTP_VERSION` environment variable.
///
/// When `ERLY_OTP_VERSION` is set and non-empty, the command is wrapped
/// as `mise exec erlang@{version} -- {program}` so the pinned OTP row
/// is used rather than whatever is first on `PATH`.
pub fn otp_command(program: &str) -> Command {
    match std::env::var("ERLY_OTP_VERSION") {
        Ok(version) if !version.trim().is_empty() => {
            let mut cmd = Command::new("mise");
            cmd.arg("exec")
                .arg(format!("erlang@{}", version.trim()))
                .arg("--")
                .arg(program);
            cmd
        }
        _ => Command::new(program),
    }
}

/// Returns `true` when an `ERLY_OTP_VERSION` row has been explicitly
/// selected (non-empty value).  Used to distinguish "toolchain absent
/// from PATH" (self-skip) from "toolchain absent but a matrix row was
/// requested" (hard failure).
pub fn matrix_row_required() -> bool {
    std::env::var("ERLY_OTP_VERSION")
        .ok()
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

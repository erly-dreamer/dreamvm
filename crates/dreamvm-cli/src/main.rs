//! The `dreamvm` binary: a thin shim over `dreamvm_cli::run()`.
//!
//! All CLI logic -- composition-root wiring, argv[0]-aware OTP-compat dispatch,
//! subcommand routing -- lives in the `dreamvm_cli` library so that `dreamvm
//! build` (E1 assembly, `docs/rust-interop/07-assembly.md`) can generate an
//! equivalent bin crate that links third-party native crates in and delegates
//! to the same entry point. This binary is that generated shim's degenerate
//! case: no extra native crates, no `register_build_info` stamp.

use std::process::ExitCode;

fn main() -> ExitCode {
    dreamvm_cli::run()
}

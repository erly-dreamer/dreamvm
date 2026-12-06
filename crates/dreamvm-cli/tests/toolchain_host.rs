//! An application executable that embeds DREAM and runs the embedded
//! toolchain through `dreamvm_runner::toolchain`.
//!
//! This test binary is that application: its `main` calls `dispatch()` first,
//! as an application would, then either acts as the host (when the test
//! starts it in one of its host modes) or runs the tests. Each test
//! starts this same executable again as the host, so `mix`, `erl`, and the
//! other tool names that Mix and `peer` start resolve back to it.
//!
//! The harness speaks the part of the libtest command line `cargo test` and
//! `cargo nextest` use: `--list --format terse [--ignored]`, and a test name
//! with `--exact`.
//!
//! The toolchain API runs on Unix; elsewhere this binary has no tests.

#[cfg(unix)]
mod support;
#[cfg(unix)]
#[path = "toolchain_host/unix.rs"]
mod unix;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix::main()
}

#[cfg(not(unix))]
fn main() {}

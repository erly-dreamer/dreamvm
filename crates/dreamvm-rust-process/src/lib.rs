//! Runtime hosting for Rust services with DREAM process identity.
//!
//! A [`RustProcess`] implementation receives messages through a normal DREAM
//! mailbox and participates in links, monitors, registration, and shutdown.
//! [`RustProcessHost`] is the object driven by the scheduler or native process
//! kernel. It keeps the Rust state in a resource so teardown closes that state
//! deterministically.
//!
//! The default `beam` feature adds BEAM receive-trace events. A
//! `native-processes` build retains the same mailbox token transitions without
//! linking the Erlang BIF implementation crate.

#![forbid(unsafe_code)]

mod host;
mod spawn;
mod trait_def;

#[cfg(test)]
mod tests;

// The hook lives in dreamvm-gc so both dreamvm-process and dreamvm-sched can
// use it without introducing an upward dependency on this host adapter.
pub use dreamvm_gc::ForceCloseResourceDropHook;

pub use host::{DriveOutcome, DriveRustProcess, RustProcessHost, take_native_message};
pub use spawn::spawn_rust_process;
pub use trait_def::{ExitDisposition, RustProcess};

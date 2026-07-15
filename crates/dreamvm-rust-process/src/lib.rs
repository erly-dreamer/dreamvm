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

// Re-export the real ResourceDropHook under the name callers expect from B2.
// ForceCloseResourceDropHook lives in dreamvm-gc (layer 6) so that the two
// production call sites in dreamvm-process (layer 6) and dreamvm-sched (layer 7)
// can import it without a layer violation.
pub use dreamvm_gc::ForceCloseResourceDropHook;

pub use host::{DriveOutcome, DriveRustProcess, RustProcessHost, take_native_message};
pub use spawn::spawn_rust_process;
pub use trait_def::RustProcess;

//! `dreamvm-rust-process`: Rust-as-BEAM-process host.
//!
//! ## What this crate is
//!
//! Lets a Rust struct act as a first-class BEAM process: the struct
//! implements `RustProcess` and receives messages from a `Mailbox`,
//! sends messages back, and participates in the process table with a
//! real `Pid`.
//!
//! This is the first real consumer of `dreamvm-resources` (v0.4 B2,
//! post-mortem item #9): the `RustProcessHost` wraps the process state
//! in a `Resource<T>` so the GC drop hook fires on process exit.
//!
//! ## ResourceDropHook wiring (B2)
//!
//! B2 ships `ForceCloseResourceDropHook` in `dreamvm-gc`. That hook is
//! the GC resource-drop hook installed at:
//! - `dreamvm-sched::Scheduler::run_one` (the per-slot `gc_minor` call).
//! - `dreamvm-process::SignalDispatch::hibernate`.
//!
//! `ForceCloseResourceDropHook` calls `ResourceRef::close()` on every
//! `Repr::Resource` term the GC collects, ensuring the wrapped Rust value
//! is dropped deterministically rather than waiting for Arc refcount
//! exhaustion.  See `dreamvm_gc::ForceCloseResourceDropHook` for the
//! OTP analogy (`erts/emulator/beam/erl_nif.c:2955-2972`:
//! `nif_resource_dtor_prologue` / `run_resource_dtor`).
//!
//! ## Layer
//!
//! Layer 7. Depends on `dreamvm-term` (4), `dreamvm-resources` (5),
//! `dreamvm-mailbox` (5), `dreamvm-gc` (6), `dreamvm-process` (6).
//! Does not depend on anything above layer 7.
//!
//! ## Runtime stance
//!
//! Sans-scheduler at v0.4: `RustProcessHost` is driven synchronously by
//! the caller (or by integration test code). Full scheduler integration
//! (appearing in the `Scheduler` run queue alongside BEAM processes)
//! is deferred to the ticket that needs it; the process table wiring
//! and `Pid` allocation are real at v0.4.
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-rust-process.md`.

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

pub use host::{DriveRustProcess, RustProcessHost, take_native_message};
pub use spawn::spawn_rust_process;
pub use trait_def::RustProcess;

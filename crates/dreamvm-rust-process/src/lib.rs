//! Host Rust code as DREAM processes with real pids, mailboxes, links, and
//! monitors.
//!
//! A [`RustProcess`] implementation is a Rust value that receives terms from
//! an ordinary process-table mailbox and returns zero or more reply terms per
//! message. [`RustProcessHost`] drives that implementation: it drains the
//! mailbox, dispatches each message through `handle_message`, and owns the
//! resource wrapper whose closure runs `T::drop` deterministically on exit.
//! The doc-hidden [`spawn_rust_process`] adapter admits a process directly to a
//! `ProcessTable` for low-level composition and focused tests.
//!
//! Most application authors do not use this crate directly. The process and
//! service APIs in `dreamvm-native` and the process homes in
//! `dreamvm-host-runtime` build on its shared host machinery; depend on it
//! directly only for lower-level scheduler composition or focused integration
//! tests.
//!
//! # Low-level composition
//!
//! A focused test can admit an echo process into a bare `ProcessTable`, send it
//! a term, and drive the host to collect its replies:
//!
//! ```
//! use std::sync::Arc;
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_process::{ProcessTable, SpawnOpts};
//! use dreamvm_rust_process::{RustProcess, spawn_rust_process};
//! use dreamvm_term::Term;
//!
//! struct Echo;
//! impl RustProcess for Echo {
//!     fn handle_message(&mut self, msg: Term) -> Vec<Term> {
//!         vec![msg]
//!     }
//! }
//!
//! let atom_table = Arc::new(AtomTable::new(64));
//! let mut table = ProcessTable::new(atom_table);
//! let (pid, mut host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table)?;
//! table.send(&pid, Term::from(42_i64));
//! let replies = host.drive(&mut table);
//! assert_eq!(replies, vec![Term::from(42_i64)]);
//! # Ok::<(), dreamvm_process::SpawnLimitError>(())
//! ```
//!
//! # Background
//!
//! DREAM hosts Rust code as BEAM processes. A native process has the same
//! identity and lifecycle as a bytecode process: a pid allocated from the same
//! counter, a normal mailbox, links, monitors, registration, trace-token
//! transitions, and exit-signal propagation. Other processes send to its pid
//! through the process table; the scheduler drives the host to dispatch each
//! message.
//!
//! This crate is the synchronous callback core. The higher-level homes most
//! authors use, an async Tokio task, a bounded OS thread, and a VM-owned
//! stackful fiber, live in `dreamvm-host-runtime` and are re-exported by
//! `dreamvm-native`. Those homes forward mailbox messages to their own
//! execution context; the [`RustProcess`] trait implemented here is the
//! synchronous surface they reduce to.
//!
//! `handle_message` runs on the thread that calls `drive`. It must not block a
//! scheduler thread; work that waits on I/O or performs blocking calls belongs
//! in the async, thread, or fiber home, not in this callback.
//!
//! # Core entry points
//!
//! - [`RustProcess`]: the synchronous message callback a Rust type implements.
//! - [`RustProcessHost`]: drives one implementation against a `ProcessTable`.
//! - [`DriveRustProcess`]: the object-safe view a scheduler uses to drive a
//!   heterogeneous set of hosts.
//! - [`spawn_rust_process`]: the doc-hidden bare-table composition adapter.
//!
//! # Related crates
//!
//! - `dreamvm-process` owns the `ProcessTable`, mailboxes, pids, admission,
//!   and exit lifecycle this crate drives against.
//! - `dreamvm-host-runtime` constructs the async, thread, and fiber homes and
//!   wires them into the scheduler.
//! - `dreamvm-native` is the facade re-exporting the author-facing process and
//!   service APIs.
//! - `dreamvm-gc` owns `ForceCloseResourceDropHook`, the deterministic
//!   teardown hook this crate re-exports.
//!
//! # Runtime stance and limitations
//!
//! This crate forbids unsafe code and performs no I/O of its own. It does not
//! execute bytecode, schedule Tokio tasks, or define the application-facing
//! SDK.
//!
//! Every native process is spawned with `message_queue_data = off_heap`.
//! Native hosts run no bytecode and therefore reach no ordinary interpreter GC
//! boundary; keeping mailbox terms outside the BEAM heap prevents uncollected
//! mailbox copies and makes a term safe to forward to a host task that may
//! consume it after the scheduler turn ends.
//!
//! # Features
//!
//! - `beam` (default) enables ordinary BEAM receive and sequential-trace
//!   events and implies `native-processes`.
//! - `native-processes` keeps the mailbox and trace-token state transitions
//!   without depending on the Erlang BIF implementation crate. This is the mode
//!   the native-only SDK build uses.
//!
//! The feature choice does not change pid, mailbox, admission, or lifecycle
//! semantics.

#![forbid(unsafe_code)]

mod host;
mod spawn;
mod trait_def;

#[cfg(test)]
mod tests;

// The hook lives in dreamvm-gc so both dreamvm-process and dreamvm-sched can
// use it without introducing an upward dependency on this host adapter.
pub use dreamvm_gc::ForceCloseResourceDropHook;

pub use host::{
    DriveOutcome, DriveRustProcess, RustProcessHost, take_native_message,
    take_native_message_with_residents,
};
#[doc(hidden)]
pub use spawn::{prepare_reserved_rust_process, spawn_rust_process};
pub use trait_def::{ExitDisposition, RustProcess};

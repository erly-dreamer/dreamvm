//! Spawn helper for `RustProcess` implementations.

use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::Resource;
use erly_symbols::Pid as ErlPid;

use crate::host::RustProcessHost;
use crate::trait_def::RustProcess;

// ---------------------------------------------------------------------------
// spawn_rust_process
// ---------------------------------------------------------------------------

/// Spawn a Rust process into the process table.
///
/// Allocates a PID via `table.spawn()`, wraps the `RustProcess` impl in a
/// `Resource<T>` (so the GC drop hook fires on process exit), constructs a
/// `RustProcessHost`, and returns both the canonical `ErlPid` and the host.
///
/// ## Why the host is returned
///
/// At v0.4 the full `Scheduler` loop does not yet know how to drive a
/// `RustProcessHost` (the scheduler drives `Task<P>` / `ProcessImpl<P>`
/// which is tied to BEAM bytecode execution). The caller drives the host
/// directly: call `host.drive()` to flush pending mailbox messages.
///
/// Full scheduler integration (the host appearing in the run queue alongside
/// BEAM processes) is deferred to the milestone that needs it.
///
/// ## Process table registration
///
/// `table.spawn()` inserts the process into the table with `Runnable` status,
/// allocating a real `ErlPid` from the same counter used for BEAM processes.
/// The process identity (PID) is therefore globally valid: other processes can
/// send messages to the returned `ErlPid` via `table.send()`, and those
/// messages will arrive in the host's mailbox.
///
/// ## OTP analogy
///
/// Analogous to `erlang:spawn(fun() -> native_rust_loop() end)` where the
/// "native_rust_loop" is the `handle_message` implementation.
///
/// ## Example
///
/// ```rust
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::{ProcessTable, SpawnOpts};
/// use dreamvm_rust_process::{RustProcess, spawn_rust_process};
/// use dreamvm_term::Term;
///
/// struct Echo;
/// impl RustProcess for Echo {
///     fn handle_message(&mut self, msg: Term) -> Vec<Term> {
///         vec![msg] // echo back
///     }
/// }
///
/// let atom_table = Arc::new(AtomTable::new(64));
/// let mut table = ProcessTable::new(Arc::clone(&atom_table));
/// let (pid, mut host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table);
/// table.send(&pid, Term::from(42_i64));
/// let replies = host.drive(&mut table);
/// assert_eq!(replies, vec![Term::from(42_i64)]);
/// ```
pub fn spawn_rust_process<T: RustProcess>(
    impl_value: T,
    opts: SpawnOpts,
    table: &mut ProcessTable,
) -> (ErlPid, RustProcessHost<T>) {
    let pid = table.spawn(opts);
    // Wrap the impl in a Resource<T> so the GC can fire the drop hook when
    // the process exits. At v0.4 the Resource wraps the impl directly; a
    // future milestone may wrap a richer per-process state struct.
    let resource = Resource::new(impl_value);
    let host = RustProcessHost::new(pid.clone(), resource);
    (pid, host)
}

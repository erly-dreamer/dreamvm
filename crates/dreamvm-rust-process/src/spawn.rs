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
///
/// ## Message-queue residency: `off_heap`, always
///
/// Every native process is spawned with `message_queue_data = off_heap` --
/// OTP's process flag (`erlang.erl:8176`: "*All* messages in the message queue
/// will be stored outside the process heap. This implies that *no* messages in
/// the message queue will be part of a garbage collection of the process"),
/// forced here rather than left to the caller's [`SpawnOpts`].
///
/// It is not a tuning knob for this tier; it is the only correct residency, for
/// two independent reasons:
///
/// - **The BEAM-side heap of a native process is never collected.** A native
///   process runs no bytecode, so it never reaches the interpreter's
///   slot-boundary GC -- the scheduler's only garbage-collection point. With
///   `on_heap` residency, `Process::copy_message_home` copies every inbound
///   message into the process's young region, and nothing ever sweeps it: the
///   heap grew strictly linearly with message traffic, forever, on every native
///   pid on the node (the long-lived system hosts -- net_kernel, file_server,
///   io_server, code_server, global, erpc -- most of all). Measured before this
///   flag: 5000 messages consumed, mailbox empty, 200_000 live cells retained.
/// - **The message outlives the scheduler thread.** A host forwards the inbound
///   `Term` to its tokio drive task (`SupervisedGenServer::handle_message`), so
///   the term is read on ANOTHER thread, later. An arena-resident term handed
///   across that boundary would dangle the moment its region was reclaimed;
///   `off_heap` makes it a heap-independent value, which is what that hand-off
///   has always needed.
///
/// The two reasons cancel: because messages are off-heap, a native process's
/// heap holds nothing, so having no GC point costs nothing.
pub fn spawn_rust_process<T: RustProcess>(
    impl_value: T,
    mut opts: SpawnOpts,
    table: &mut ProcessTable,
) -> (ErlPid, RustProcessHost<T>) {
    opts.message_queue_data_off_heap = Some(true);
    let pid = table.spawn(opts);
    // Wrap the impl in a Resource<T> so the GC can fire the drop hook when
    // the process exits. At v0.4 the Resource wraps the impl directly; a
    // future milestone may wrap a richer per-process state struct.
    let resource = Resource::new_unregistered(impl_value);
    let host = RustProcessHost::new(pid.clone(), resource);
    (pid, host)
}

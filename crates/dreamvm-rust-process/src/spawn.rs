//! Spawn helper for `RustProcess` implementations.

use dreamvm_process::{PendingMessageTracker, ProcessTable, SpawnLimitError, SpawnOpts};
use dreamvm_resources::Resource;
use dreamvm_term::Pid as DreamPid;

use crate::host::RustProcessHost;
use crate::trait_def::RustProcess;

/// Prepare one Rust host for a PID whose process admission is still private.
///
/// Scheduler-owned admission uses this before publishing either a root Active
/// resident or a child PendingSpawn resident. The returned tracker is installed
/// on that private candidate before its directory generation becomes visible.
#[doc(hidden)]
pub fn prepare_reserved_rust_process<T: RustProcess>(
    pid: DreamPid,
    impl_value: T,
) -> (RustProcessHost<T>, Option<PendingMessageTracker>) {
    let pending_messages = impl_value.pending_message_tracker();
    let resource = Resource::new_unregistered(impl_value);
    (RustProcessHost::new(pid, resource), pending_messages)
}

// ---------------------------------------------------------------------------
// spawn_rust_process
// ---------------------------------------------------------------------------

/// Spawn a Rust process into the process table.
///
/// Allocates a PID via [`ProcessTable::try_spawn`], wraps the `RustProcess` impl in a
/// `Resource<T>` (so the GC drop hook fires on process exit), constructs a
/// `RustProcessHost`, and returns both the VM-owned pid and the host.
///
/// # Process table registration
///
/// `table.try_spawn()` inserts the process into the table with `Runnable` status,
/// allocating a real pid from the same counter used for BEAM processes.
/// The process identity (PID) is therefore globally valid: other processes can
/// send messages to the returned pid via `table.send()`, and those
/// messages will arrive in the host's mailbox.
///
/// # OTP analogy
///
/// Analogous to `erlang:spawn(fun() -> native_rust_loop() end)` where the
/// "native_rust_loop" is the `handle_message` implementation.
///
/// # Examples
///
/// ```rust
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::{ProcessTable, SpawnOpts};
/// use dreamvm_rust_process::{RustProcess, spawn_rust_process};
/// #[cfg(feature = "term-heap-kernel-migration")]
/// use dreamvm_term::OwnedTerm;
/// #[cfg(not(feature = "term-heap-kernel-migration"))]
/// use dreamvm_term::Term;
///
/// struct Echo;
/// impl RustProcess for Echo {
///     #[cfg(not(feature = "term-heap-kernel-migration"))]
///     fn handle_message(&mut self, msg: Term) -> Vec<Term> {
///         vec![msg] // echo back
///     }
///
///     #[cfg(feature = "term-heap-kernel-migration")]
///     fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
///         vec![msg]
///     }
/// }
///
/// let atom_table = Arc::new(AtomTable::new(64));
/// let mut table = ProcessTable::new(Arc::clone(&atom_table));
/// let (pid, _host) = spawn_rust_process(Echo, SpawnOpts::default(), &mut table)?;
/// assert!(table.contains(&pid));
/// # Ok::<(), dreamvm_process::SpawnLimitError>(())
/// ```
///
/// # Errors
///
/// Returns [`SpawnLimitError`] when the process table has reached its configured
/// process-count limit. No pid or host resource is allocated on failure.
///
/// # Message-queue residency
///
/// Every native process is spawned with `message_queue_data = off_heap`,
/// OTP's `off_heap` message-queue residency ("*All* messages in the message
/// queue will be stored outside the process heap. This implies that *no*
/// messages in the message queue will be part of a garbage collection of the
/// process"), forced here rather than left to the caller's [`SpawnOpts`].
///
/// It is not a tuning knob for this tier; it is the only correct residency, for
/// two independent reasons:
///
/// - **The BEAM-side heap of a native process is never collected.** A native
///   process runs no bytecode, so it never reaches the interpreter's
///   slot-boundary GC, the scheduler's only garbage-collection point. With
///   `on_heap` residency, `Process::copy_message_home` copies every inbound
///   message into the process's young region, and nothing ever sweeps it: the
///   heap grew strictly linearly with message traffic, forever, on every native
///   pid on the node (the long-lived system hosts: net_kernel, file_server,
///   io_server, code_server, global, erpc, most of all). Measured before this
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
///
/// # Panics
///
/// Never panics. `table.get_mut(&pid)` looks up the pid that
/// `table.try_spawn(opts)` just returned from the same `table`, so the
/// entry is always resident at that point.
#[doc(hidden)]
pub fn spawn_rust_process<T: RustProcess>(
    impl_value: T,
    mut opts: SpawnOpts,
    table: &mut ProcessTable,
) -> Result<(DreamPid, RustProcessHost<T>), SpawnLimitError> {
    opts.message_queue_data_off_heap = Some(true);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let pending_messages = impl_value.pending_message_tracker();
        let pid = table.try_spawn(opts)?;
        if let Some(tracker) = pending_messages {
            table
                .get_mut(&pid)
                .expect("a newly spawned native process is resident")
                .install_pending_message_tracker(tracker);
        }
        let resource = Resource::new_unregistered(impl_value);
        let host = RustProcessHost::new(pid.clone(), resource);
        Ok((pid, host))
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let mut reserved = table.reserve_direct_process(opts)?;
        let pid = reserved.pid().clone();
        let (host, pending_messages) = prepare_reserved_rust_process(pid.clone(), impl_value);
        reserved.prepare_native_child(pending_messages, false, std::any::type_name::<T>());
        let published = reserved.publish(table);
        assert_eq!(published, pid, "native admission publishes its exact pid");
        Ok((pid, host))
    }
}

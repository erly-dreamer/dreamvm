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
/// Reserves a PID, prepares the host and pending-message tracker privately,
/// then publishes the resident process and returns its PID and host.
///
/// # Examples
///
/// ```rust
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::{ProcessTable, SpawnOpts};
/// use dreamvm_rust_process::{RustProcess, spawn_rust_process};
/// use dreamvm_term::OwnedTerm;
///
/// struct Echo;
/// impl RustProcess for Echo {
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
/// Native hosts enforce the Erlang-facing off-heap mailbox flag. The scheduler
/// still owns their resident message storage and heap collection. Receiving
/// detaches an immutable owned message before removing its mailbox entry; that
/// message can outlive the scheduler slot without borrowing the resident heap.
#[doc(hidden)]
pub fn spawn_rust_process<T: RustProcess>(
    impl_value: T,
    mut opts: SpawnOpts,
    table: &mut ProcessTable,
) -> Result<(DreamPid, RustProcessHost<T>), SpawnLimitError> {
    opts.message_queue_data_off_heap = Some(true);
    let mut reserved = table.reserve_direct_process(opts)?;
    let pid = reserved.pid().clone();
    let (host, pending_messages) = prepare_reserved_rust_process(pid.clone(), impl_value);
    reserved.prepare_native_child(pending_messages, false, std::any::type_name::<T>());
    let published = reserved.publish(table);
    assert_eq!(published, pid, "native admission publishes its exact pid");
    Ok((pid, host))
}

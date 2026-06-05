//! Process-ownership attribution for async-BIF resource handles (K1 remnant).
//!
//! The K1 trap substrate was migrated from a global `Mutex<HashMap<Pid,
//! PendingTrap>>` registry to per-process `pending_trap` futures in task #4
//! (chunks 1-6). This module now holds only the `CURRENT_PID` thread-local
//! that lets blocking BIFs record socket-handle ownership at construction time
//! (`tcp.rs`, `tls.rs`).
//!
//! # Attribution-only contract
//!
//! [`owning_pid_attribution`] returns the pid of the process the scheduler is
//! currently driving. BIFs use it to stamp new socket/TLS resources with their
//! owner so that `close_owned_sockets_for_owner` can clean up on process exit.
//! This is the **only** surviving use of `CURRENT_PID`; all trap-arming uses
//! (`arm`, `drain`, `cancel`, `set_pending_trap`, `take_pending_trap`) were
//! deleted in task #4 chunk 6.
//!
//! # What was deleted (task #4 chunk 6)
//!
//! - `TrapResult`, `PendingTrap`, `CompletedTrap` types.
//! - Global `Registry` (`Mutex<HashMap<Pid, PendingTrap>>`).
//! - `arm`, `drain`, `has_pending`, `cancel`, `retain` functions.
//! - `PENDING_TRAP` thread-local (`Cell<bool>`).
//! - `set_pending_trap`, `take_pending_trap` functions.
//!
//! The per-process `Process.pending_trap` field (installed by the interpreter
//! when a BIF returns `BifReturn::Trap(future)`) and the per-process polling
//! loop in `Scheduler::resume_completed_traps` are the surviving substrate.

use std::cell::RefCell;

use dreamvm_term::Pid;

thread_local! {
    /// The pid of the process the scheduler is currently driving. Set by the
    /// scheduler around each slot's dispatch via [`set_current_pid`]; read by a
    /// blocking BIF body via [`owning_pid_attribution`] to stamp newly created
    /// socket/TLS resources with their owner. `None` outside a scheduler slot
    /// (pure-BIF unit tests, off-slot calls).
    static CURRENT_PID: RefCell<Option<Pid>> = const { RefCell::new(None) };
}

/// Record the pid of the process about to run a scheduler slot.
///
/// The scheduler calls this immediately before driving the process and
/// [`clear_current_pid`] immediately after.
pub fn set_current_pid(pid: Pid) {
    CURRENT_PID.with(|c| *c.borrow_mut() = Some(pid));
}

/// Clear the current-process pid after a scheduler slot ends.
pub fn clear_current_pid() {
    CURRENT_PID.with(|c| *c.borrow_mut() = None);
}

/// The pid of the process currently running on this scheduler thread, if any.
///
/// Exposed for internal callers that need it; prefer [`owning_pid_attribution`]
/// at use sites where the attribution-only intent should be explicit.
pub fn current_pid() -> Option<Pid> {
    CURRENT_PID.with(|c| c.borrow().clone())
}

/// The pid of the process whose socket resources are being attributed.
///
/// Attribution-only surface for [`current_pid`]. **MUST NOT be used for trap
/// arming** -- that mechanism was deleted in task #4 chunk 6. The sole valid
/// use is recording socket/TLS handle ownership at resource-construction time
/// (e.g. `tcp.rs:340`, `tls.rs:419`), so that `close_owned_sockets_for_owner`
/// can clean up on process exit. `None` when called off a scheduler slot (unit
/// tests, HO-BIF re-entries), in which case resource attribution is skipped.
pub fn owning_pid_attribution() -> Option<Pid> {
    CURRENT_PID.with(|c| c.borrow().clone())
}

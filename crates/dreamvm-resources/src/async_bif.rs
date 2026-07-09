//! Process-ownership attribution for async-BIF resource handles (K1 remnant).
//!
//! The K1 trap substrate was migrated from a global `Mutex<HashMap<Pid,
//! PendingTrap>>` registry to per-process `pending_trap` futures in task #4
//! (chunks 1-6). This module now holds only the per-VM current-pid attribution
//! that lets blocking BIFs record socket-handle ownership at construction time
//! (`tcp.rs`, `tls.rs`).
//!
//! # Per-VM attribution (task #39e -- Phase 2)
//!
//! The current-pid slot used to be a bare `thread_local!` (`CURRENT_PID`).
//! With single-pool DREAM that gave effective per-scheduler isolation because
//! each scheduler owned its OS thread, but the model would break the moment
//! two schedulers shared a thread (multi-pool, work-stealing). Phase 2 lifts
//! the slot onto a per-VM [`AsyncBifVmState`] struct that each `Scheduler`
//! owns in an `Arc` and installs into the slot-scoped thread-local
//! [`CURRENT_VM_STATE`] alongside the [`VmRegistries`] and
//! [`SocketDeliveryRegistry`] arcs (Phase 1.5 / Phase 2 of the per-VM chain).
//!
//! Cross-VM isolation contract: two Schedulers in the same process each carry
//! their own `Arc<AsyncBifVmState>` and install distinct arcs per slot. The
//! scheduler hot path publishes the current pid in a slot-local thread cell and
//! marks the owning `AsyncBifVmState` as executing. An
//! `owning_pid_attribution()` read inside a slot returns the pid stamped for
//! that slot, never a pid from a sibling VM.
//!
//! # Attribution-only contract
//!
//! [`owning_pid_attribution`] returns the pid of the process the scheduler is
//! currently driving. BIFs use it to stamp new socket/TLS resources with their
//! owner so that `close_owned_sockets_for_owner` can clean up on process exit.
//! This is the **only** surviving use of the current-pid slot; all trap-arming
//! uses (`arm`, `drain`, `cancel`, `set_pending_trap`, `take_pending_trap`)
//! were deleted in task #4 chunk 6.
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
//! when a BIF returns `NativeOutcome::Trap(future)`) and the per-process polling
//! loop in `Scheduler::resume_completed_traps` are the surviving substrate.

use std::cell::RefCell;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

use dreamvm_term::Pid;

/// Per-VM mutable state for the async-BIF attribution slot.
///
/// Each `Scheduler` owns one of these inside an `Arc` and installs it via
/// [`set_current_vm_state`] at the top of every dispatch slot.  The
/// surviving payload is the pid being driven this slot, used to attribute
/// newly-created socket/TLS resources to their owner.
pub struct AsyncBifVmState {
    /// Pid of the process the Scheduler is dispatching in the current slot,
    /// or `None` outside a slot. Written by
    /// [`set_current_pid`]/[`clear_current_pid`], read by
    /// [`owning_pid_attribution`].
    ///
    /// The scheduler slot fast path uses `CURRENT_SLOT_PID` instead of this
    /// lock. This field remains the direct-state API for off-slot tests and
    /// callers that explicitly manipulate an `AsyncBifVmState`.
    current_pid: RwLock<Option<Pid>>,

    /// Whether this scheduler is currently executing a process slot.
    ///
    /// Run-queue observers only need the executing bit, not the pid payload, so
    /// the scheduler hot path updates this atomically instead of taking the
    /// `current_pid` lock every slot.
    executing: AtomicBool,
}

impl AsyncBifVmState {
    /// Create an empty per-VM async-BIF state.
    pub fn new() -> Self {
        Self {
            current_pid: RwLock::new(None),
            executing: AtomicBool::new(false),
        }
    }

    /// Write the current-slot pid into this VM's state.  Called by the
    /// Scheduler immediately before dispatching the slot's process.
    pub fn set_current_pid(&self, pid: Pid) {
        if let Ok(mut slot) = self.current_pid.write() {
            *slot = Some(pid);
        }
        self.mark_executing();
    }

    /// Clear the current-slot pid in this VM's state.  Called by the
    /// Scheduler immediately after the dispatch slot returns.
    pub fn clear_current_pid(&self) {
        if let Ok(mut slot) = self.current_pid.write() {
            *slot = None;
        }
        self.clear_executing();
    }

    /// Read the current-slot pid.  `None` if no slot is active or the lock
    /// is poisoned.
    pub fn current_pid(&self) -> Option<Pid> {
        self.current_pid.read().ok().and_then(|g| g.clone())
    }

    /// `true` while the owning scheduler is executing a process slot.
    pub fn is_executing(&self) -> bool {
        self.executing.load(Ordering::Relaxed)
    }

    fn mark_executing(&self) {
        self.executing.store(true, Ordering::Relaxed);
    }

    fn clear_executing(&self) {
        self.executing.store(false, Ordering::Relaxed);
    }
}

impl Default for AsyncBifVmState {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    /// The per-VM async-BIF state installed by the Scheduler driving the
    /// current slot. `None` outside a slot (unit tests, off-slot BIF calls);
    /// BIFs fall back to a process-wide default in that case (see
    /// [`fallback_vm_state`]) so legacy unit tests that never set up a
    /// Scheduler keep working.
    static CURRENT_VM_STATE: RefCell<Option<Arc<AsyncBifVmState>>> =
        const { RefCell::new(None) };

    /// Current process pid for the active scheduler slot on this OS thread.
    ///
    /// This is the hot attribution payload read by socket, port, and native BIF
    /// paths. The per-VM state above still supplies cross-VM identity and the
    /// run-queue executing bit, but reading the pid itself does not need an
    /// `RwLock` on the scheduler thread.
    static CURRENT_SLOT_PID: RefCell<Option<Pid>> = const { RefCell::new(None) };
}

/// Install `state` as the per-VM async-BIF state for the running scheduler
/// slot.  Paired with [`clear_current_vm_state`] at slot end; mirrors the
/// `vm_registries::set_current_vm` / `socket_delivery::set_current_registry`
/// install discipline.
pub fn set_current_vm_state(state: Arc<AsyncBifVmState>) {
    CURRENT_VM_STATE.with(|c| *c.borrow_mut() = Some(state));
    CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = None);
}

/// Remove the per-VM async-BIF state from the slot-scoped thread-local.
pub fn clear_current_vm_state() {
    CURRENT_VM_STATE.with(|c| {
        let mut slot = c.borrow_mut();
        if let Some(state) = slot.as_ref() {
            state.clear_executing();
        }
        *slot = None;
    });
    CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = None);
}

/// The slot-scoped per-VM async-BIF state, if a scheduler slot is currently
/// active on this thread.
pub fn current_vm_state() -> Option<Arc<AsyncBifVmState>> {
    CURRENT_VM_STATE.with(|c| c.borrow().clone())
}

/// Per-thread fallback used by off-slot BIF callers (unit tests that
/// exercise BIFs without spinning up a Scheduler).
///
/// Cross-VM isolation still holds *between schedulers*: schedulers each carry
/// their own `Arc` and install it; only off-slot legacy paths touch the
/// fallback.  The fallback is **per OS thread** rather than process-wide so
/// parallel cargo-test threads don't interfere with each other's
/// `set_current_pid` / `clear_current_pid` -- preserving the implicit
/// isolation the old bare `thread_local! CURRENT_PID` gave us.
///
/// Pre-1.0 we accept that off-slot callers on the *same* thread share state;
/// they did before this migration too, via the thread-local. Multi-tenant is
/// explicitly v0.6-OUT (CLAUDE.md trust model).
pub fn fallback_vm_state() -> Arc<AsyncBifVmState> {
    thread_local! {
        static THREAD_FALLBACK: Arc<AsyncBifVmState> =
            Arc::new(AsyncBifVmState::new());
    }
    THREAD_FALLBACK.with(Arc::clone)
}

/// The slot-scoped current VM state, or the per-thread fallback when off-slot.
pub fn current_or_fallback() -> Arc<AsyncBifVmState> {
    current_vm_state().unwrap_or_else(fallback_vm_state)
}

/// Install the scheduler slot's attribution state and pid in one hot-path step.
///
/// This is the scheduler-facing variant of `set_current_vm_state` plus
/// `set_current_pid`. It preserves the per-VM executing bit for scheduler
/// statistics while keeping the pid payload in thread-local storage, avoiding a
/// lock write on every compute slot.
pub fn set_current_slot(state: Arc<AsyncBifVmState>, pid: Pid) {
    state.mark_executing();
    CURRENT_VM_STATE.with(|c| *c.borrow_mut() = Some(state));
    CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = Some(pid));
}

/// Lightweight per-slot PID update when [`set_current_vm_state`] has already
/// installed the `Arc<AsyncBifVmState>` for the outer loop lifetime.
///
/// Avoids the per-slot `Arc::clone` + `RefCell` swap that
/// [`set_current_slot`] pays, at the cost of requiring the caller to guarantee
/// `CURRENT_VM_STATE` is already `Some` (via [`set_current_vm_state`] or
/// [`install_slot_vm_state`]). The `executing` flag is toggled directly on
/// `state` without going through the thread-local.
#[inline]
pub fn set_slot_pid_only(state: &AsyncBifVmState, pid: Pid) {
    state.mark_executing();
    CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = Some(pid));
}

/// Lightweight per-slot PID clear, the counterpart to
/// [`set_slot_pid_only`].
#[inline]
pub fn clear_slot_pid_only(state: &AsyncBifVmState) {
    state.clear_executing();
    CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = None);
}

/// Clear the scheduler slot installed by [`set_current_slot`].
pub fn clear_current_slot() {
    CURRENT_VM_STATE.with(|c| {
        let mut slot = c.borrow_mut();
        if let Some(state) = slot.as_ref() {
            state.clear_executing();
        }
        *slot = None;
    });
    CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = None);
}

/// Record the pid of the process about to run a scheduler slot.
///
/// The scheduler calls this immediately before driving the process and
/// [`clear_current_pid`] immediately after.  The write lands on the
/// slot-installed `Arc<AsyncBifVmState>` (or the fallback off-slot), so two
/// Schedulers each see only the pid they themselves stamped.
pub fn set_current_pid(pid: Pid) {
    if let Some(state) = current_vm_state() {
        CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = Some(pid.clone()));
        state.set_current_pid(pid);
    } else {
        fallback_vm_state().set_current_pid(pid);
    }
}

/// Clear the current-process pid after a scheduler slot ends.
pub fn clear_current_pid() {
    if let Some(state) = current_vm_state() {
        CURRENT_SLOT_PID.with(|c| *c.borrow_mut() = None);
        state.clear_current_pid();
    } else {
        fallback_vm_state().clear_current_pid();
    }
}

/// The pid of the process currently running on this scheduler slot, if any.
///
/// Exposed for internal callers that need it; prefer
/// [`owning_pid_attribution`] at use sites where the attribution-only intent
/// should be explicit.
pub fn current_pid() -> Option<Pid> {
    CURRENT_SLOT_PID
        .with(|c| c.borrow().clone())
        .or_else(|| current_or_fallback().current_pid())
}

/// The pid of the process whose socket resources are being attributed.
///
/// Attribution-only surface for [`current_pid`]. **MUST NOT be used for trap
/// arming** -- that mechanism was deleted in task #4 chunk 6. The sole valid
/// use is recording socket/TLS handle ownership at resource-construction time
/// (e.g. `tcp.rs:340`, `tls.rs:419`), so that `close_owned_sockets_for_owner`
/// can clean up on process exit. `None` when called off a scheduler slot
/// (unit tests, HO-BIF re-entries), in which case resource attribution is
/// skipped.
pub fn owning_pid_attribution() -> Option<Pid> {
    current_pid()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    #[test]
    fn two_vm_states_isolate_current_pid() {
        // Each AsyncBifVmState carries its own current_pid slot. Writing to
        // one must never bleed into the other -- the cross-VM isolation
        // invariant that the bare thread_local!() version of CURRENT_PID
        // could not give us once two schedulers ever shared a thread.
        let vm_a = Arc::new(AsyncBifVmState::new());
        let vm_b = Arc::new(AsyncBifVmState::new());

        vm_a.set_current_pid(pid(1));
        vm_b.set_current_pid(pid(2));

        assert_eq!(vm_a.current_pid(), Some(pid(1)));
        assert_eq!(vm_b.current_pid(), Some(pid(2)));

        vm_a.clear_current_pid();
        assert_eq!(vm_a.current_pid(), None);
        assert_eq!(
            vm_b.current_pid(),
            Some(pid(2)),
            "clearing vm_a must not affect vm_b"
        );
    }

    #[test]
    fn install_routes_to_installed_arc() {
        // Installing an Arc via set_current_vm_state directs the free
        // function `set_current_pid` to that Arc.  Switching arcs gives the
        // BIF reads (`owning_pid_attribution`) the new Arc's view.
        let vm_a = Arc::new(AsyncBifVmState::new());
        let vm_b = Arc::new(AsyncBifVmState::new());

        set_current_vm_state(Arc::clone(&vm_a));
        set_current_pid(pid(10));
        assert_eq!(owning_pid_attribution(), Some(pid(10)));

        set_current_vm_state(Arc::clone(&vm_b));
        // vm_b has no pid stamped yet, so the read returns None.
        assert_eq!(owning_pid_attribution(), None);

        set_current_pid(pid(11));
        assert_eq!(owning_pid_attribution(), Some(pid(11)));

        clear_current_vm_state();
        // After clearing, vm_a still holds its original stamp.
        assert_eq!(vm_a.current_pid(), Some(pid(10)));
        assert_eq!(vm_b.current_pid(), Some(pid(11)));
    }

    #[test]
    fn scheduler_slot_uses_thread_local_pid_and_executing_bit() {
        let vm = Arc::new(AsyncBifVmState::new());
        let p = pid(42);

        set_current_slot(Arc::clone(&vm), p.clone());
        assert_eq!(owning_pid_attribution(), Some(p));
        assert!(vm.is_executing());
        assert_eq!(
            vm.current_pid(),
            None,
            "the scheduler hot path keeps the pid in CURRENT_SLOT_PID"
        );

        clear_current_slot();
        assert_eq!(owning_pid_attribution(), None);
        assert!(!vm.is_executing());
    }
}

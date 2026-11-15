//! Scheduler-slot attribution for resources created by asynchronous BIFs.
//!
//! Each scheduler owns an [`AsyncBifVmState`] and installs it while running.
//! At dispatch time the scheduler publishes the current pid and marks itself
//! as executing. BIFs use [`owning_pid_attribution`] to stamp new socket and
//! TLS resources with their owner, which lets process exit close those
//! resources. Scheduler statistics use the executing flag.
//!
//! The state is scheduler-local even when several schedulers share an OS
//! thread. Installing it at the run-loop boundary prevents sequential
//! scheduler slots or thread reuse from leaking attribution between schedulers
//! or VMs. Off-slot callers use a per-thread fallback for isolated tests.
//!
//! Pending BIF futures do not live here. They belong to the process and are
//! polled by the scheduler.

use std::cell::RefCell;

#[cfg(not(loom))]
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

#[cfg(loom)]
use loom::sync::{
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
        *self
            .current_pid
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pid);
        self.mark_executing();
    }

    /// Clear the current-slot pid in this VM's state.  Called by the
    /// Scheduler immediately after the dispatch slot returns.
    pub fn clear_current_pid(&self) {
        *self
            .current_pid
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.clear_executing();
    }

    /// Read the current-slot pid.  `None` if no slot is active.
    pub fn current_pid(&self) -> Option<Pid> {
        self.current_pid
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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

struct CachedSlotPid {
    cached: Option<Pid>,
    active: bool,
}

impl CachedSlotPid {
    const fn new() -> Self {
        Self {
            cached: None,
            active: false,
        }
    }

    #[inline]
    fn activate_ref(&mut self, pid: &Pid) {
        if !self
            .cached
            .as_mut()
            .is_some_and(|existing| existing.rebind_same_origin(pid))
        {
            self.cached = Some(pid.clone());
        }
        self.active = true;
    }

    #[inline]
    fn activate_owned(&mut self, pid: Pid) {
        if !self
            .cached
            .as_mut()
            .is_some_and(|existing| existing.rebind_same_origin(&pid))
        {
            self.cached = Some(pid);
        }
        self.active = true;
    }

    #[inline]
    fn deactivate(&mut self) {
        self.active = false;
    }

    #[inline]
    fn reset(&mut self) {
        self.cached = None;
        self.active = false;
    }

    #[inline]
    fn restore(&mut self, pid: Option<Pid>) {
        self.active = pid.is_some();
        self.cached = pid;
    }

    #[inline]
    fn active_pid(&self) -> Option<Pid> {
        if self.active {
            self.cached.clone()
        } else {
            None
        }
    }
}

#[cfg(not(loom))]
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
    /// paths. Retaining one cached same-VM `Pid` across slots avoids cross-core
    /// atomic refcount traffic on `VmIdentityDomain` at every slot boundary.
    static CURRENT_SLOT_PID: RefCell<CachedSlotPid> =
        const { RefCell::new(CachedSlotPid::new()) };
}

#[cfg(loom)]
loom::thread_local! {
    static CURRENT_VM_STATE: RefCell<Option<Arc<AsyncBifVmState>>> =
        RefCell::new(None);
    static CURRENT_SLOT_PID: RefCell<CachedSlotPid> = RefCell::new(CachedSlotPid::new());
}

/// Install `state` as the per-VM async-BIF state for the running scheduler
/// slot.  Paired with [`clear_current_vm_state`] at slot end; mirrors the
/// `vm_registries::set_current_vm` / `socket_delivery::set_current_registry`
/// install discipline.
pub fn set_current_vm_state(state: Arc<AsyncBifVmState>) {
    CURRENT_VM_STATE.with(|c| *c.borrow_mut() = Some(state));
    CURRENT_SLOT_PID.with(|c| c.borrow_mut().reset());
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
    CURRENT_SLOT_PID.with(|c| c.borrow_mut().reset());
}

/// The slot-scoped per-VM async-BIF state, if a scheduler slot is currently
/// active on this thread.
pub fn current_vm_state() -> Option<Arc<AsyncBifVmState>> {
    CURRENT_VM_STATE.with(|c| c.borrow().clone())
}

/// Exact thread-local async state and process attribution before nested entry.
#[doc(hidden)]
pub struct AsyncBifContextSnapshot {
    state: Option<Arc<AsyncBifVmState>>,
    slot_pid: Option<Pid>,
    executing: bool,
}

/// Snapshot the installed async context without borrowing a TLS cell.
#[doc(hidden)]
pub fn snapshot_current_context() -> AsyncBifContextSnapshot {
    let state = current_vm_state();
    let executing = state.as_ref().is_some_and(|state| state.is_executing());
    AsyncBifContextSnapshot {
        state,
        slot_pid: CURRENT_SLOT_PID.with(|slot| slot.borrow().active_pid()),
        executing,
    }
}

/// Restore a nested entry's previous state and exact process attribution.
#[doc(hidden)]
pub fn restore_current_context(snapshot: AsyncBifContextSnapshot) {
    clear_current_vm_state();
    if let Some(state) = snapshot.state.as_ref() {
        state.executing.store(snapshot.executing, Ordering::Relaxed);
    }
    CURRENT_VM_STATE.with(|slot| *slot.borrow_mut() = snapshot.state);
    CURRENT_SLOT_PID.with(|slot| slot.borrow_mut().restore(snapshot.slot_pid));
}

/// Per-thread fallback used by off-slot BIF callers (unit tests that
/// exercise BIFs without spinning up a Scheduler).
///
/// Cross-VM isolation still holds between schedulers: schedulers each carry
/// their own `Arc` and install it; only off-slot legacy paths touch the
/// fallback. The fallback is per OS thread rather than process-wide so
/// parallel cargo-test threads do not interfere with each other's
/// `set_current_pid` / `clear_current_pid`, preserving per-thread isolation.
///
/// Off-slot callers on the same OS thread share the fallback, so it is not an
/// embedding or isolation boundary.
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

/// Lightweight per-slot PID update when [`set_current_vm_state`] has already
/// installed the `Arc<AsyncBifVmState>` for the outer loop lifetime.
///
/// Avoids a per-slot `Arc::clone` + `RefCell` swap, at the cost of requiring
/// the caller to guarantee the slot state is already installed via
/// [`set_current_vm_state`]. The
/// `executing` flag is toggled directly on
/// `state` without going through the thread-local.
#[inline]
pub fn set_slot_pid_only(state: &AsyncBifVmState, pid: Pid) {
    state.mark_executing();
    CURRENT_SLOT_PID.with(|c| c.borrow_mut().activate_owned(pid));
}

/// Borrowed per-slot PID update that rebinds `(id, serial)` in place when the
/// cached slot `Pid` already belongs to the same VM identity domain.
#[doc(hidden)]
#[inline]
pub fn set_slot_pid_only_ref(state: &AsyncBifVmState, pid: &Pid) {
    state.mark_executing();
    CURRENT_SLOT_PID.with(|c| c.borrow_mut().activate_ref(pid));
}

/// Lightweight per-slot PID clear, the counterpart to
/// [`set_slot_pid_only`].
#[inline]
pub fn clear_slot_pid_only(state: &AsyncBifVmState) {
    state.clear_executing();
    CURRENT_SLOT_PID.with(|c| c.borrow_mut().deactivate());
}

/// Record the pid of the process about to run a scheduler slot.
///
/// The scheduler calls this immediately before driving the process and
/// [`clear_current_pid`] immediately after.  The write lands on the
/// slot-installed `Arc<AsyncBifVmState>` (or the fallback off-slot), so two
/// Schedulers each see only the pid they themselves stamped.
pub fn set_current_pid(pid: Pid) {
    if let Some(state) = current_vm_state() {
        CURRENT_SLOT_PID.with(|c| c.borrow_mut().activate_ref(&pid));
        state.set_current_pid(pid);
    } else {
        fallback_vm_state().set_current_pid(pid);
    }
}

/// Clear the current-process pid after a scheduler slot ends.
pub fn clear_current_pid() {
    if let Some(state) = current_vm_state() {
        CURRENT_SLOT_PID.with(|c| c.borrow_mut().deactivate());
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
        .with(|c| c.borrow().active_pid())
        .or_else(|| current_or_fallback().current_pid())
}

/// The pid of the process whose socket resources are being attributed.
///
/// Attribution-only surface for [`current_pid`]. It must not be used for trap
/// arming. Its sole purpose is recording socket and TLS handle ownership at
/// resource-construction time, so that `close_owned_sockets_for_owner` can
/// clean up on process exit. Returns `None` when called off a scheduler slot
/// (unit tests, HO-BIF re-entries), in which case resource attribution is
/// skipped.
pub fn owning_pid_attribution() -> Option<Pid> {
    current_pid()
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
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

        set_current_vm_state(Arc::clone(&vm));
        set_slot_pid_only(&vm, p.clone());
        assert_eq!(owning_pid_attribution(), Some(p));
        assert!(vm.is_executing());
        assert_eq!(
            vm.current_pid(),
            None,
            "the scheduler hot path keeps the pid in CURRENT_SLOT_PID"
        );

        clear_slot_pid_only(&vm);
        clear_current_vm_state();
        assert_eq!(owning_pid_attribution(), None);
        assert!(!vm.is_executing());
    }

    // -- Mutex poisoning ----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_pid_lock_keeps_owner_attribution() {
        // Silently dropping the write on poison (the pre-fix `if let Ok`)
        // left `mark_executing` set with no pid, so every socket, TLS, and
        // native resource allocated during async BIF execution on that
        // scheduler lost its owner.
        let state = std::sync::Arc::new(AsyncBifVmState::new());

        let owner = std::sync::Arc::clone(&state);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.current_pid.write().expect("pid lock");
                panic!("poison the current-pid lock");
            })
            .join()
            .is_err()
        );

        state.set_current_pid(pid(7));
        assert_eq!(state.current_pid(), Some(pid(7)));
        assert!(state.is_executing());
        state.clear_current_pid();
        assert_eq!(state.current_pid(), None);
        assert!(!state.is_executing());
    }
}

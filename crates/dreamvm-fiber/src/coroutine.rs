//! Scheduler-pinned stackful coroutine wrapper (`ADR 0033`).
//!
//! # Safety
//!
//! A `corosensei::Coroutine` is `!Send` because a suspended stackful body may
//! hold thread-affine `!Send` values (such as `Rc`) across suspension points,
//! whereas the VM spawn queue transfers an unstarted coroutine from the spawner
//! to its owning scheduler shard. [`PinnedCoroutine`] provides the crate's sole
//! audited `unsafe impl Send` under three invariants:
//!
//! 1. An unstarted coroutine has no live user stack frames, and `step`
//!    commits its owning [`ThreadId`] only after that resume's fiber channel
//!    install succeeds, so a failed admission leaves the fiber unpinned.
//! 2. Once started, a fiber actor is pinned (`MigrationError::PinnedFiberSystemLimit`)
//!    and every [`PinnedCoroutine::step`] enforces a release-build `ThreadId`
//!    equality check before touching the coroutine.
//! 3. Normal teardown drops the fiber on its owning scheduler thread, resuming
//!    outside an installed channel so stack destructors unwind cleanly and the
//!    `DefaultStack` returns to the inline thread-local pool. If safe external
//!    code ever drops a started `PinnedCoroutine` on a different thread, `Drop`
//!    deliberately leaks the coroutine stack rather than running `!Send`
//!    destructors on the wrong thread.

use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_resources::core_resource::CoreResourceOwner;
use erly_symbols::{Atom, Ref as ErlRef};

use crate::channel::{self, FiberDesire, FiberResume};
use crate::handle::{Fiber, FiberDest, FiberSendError};

/// Host-supplied one-shot timer service (`send_after`, `start_timer`, `read_timer`, `cancel_timer`).
pub trait FiberTimerProvider: Send + Sync {
    /// Arm a one-shot timer delivering `payload` (or `{timeout, Ref, payload}`) after `delay`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] if the VM has stopped or `payload` cannot be wrapped.
    fn arm_timer(
        &self,
        dest: FiberDest,
        delay: Duration,
        payload: DetachedTermSlab,
        wrap_timeout_tuple: bool,
    ) -> Result<ErlRef, FiberSendError>;

    /// Return remaining duration on `timer_ref`, or `Ok(None)` if already fired or cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError::VmStopped`] if the VM has stopped.
    fn read_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError>;

    /// Cancel `timer_ref`, returning its remaining duration or `Ok(None)` if already expired.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError::VmStopped`] if the VM has stopped.
    fn cancel_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError>;
}

/// Default coroutine stack size: 1 MiB.
pub const DEFAULT_STACK_BYTES: usize = 1024 * 1024;

/// Minimum coroutine stack size enforced by [`PinnedCoroutine::from_body`].
const MIN_STACK_BYTES: usize = 64 * 1024;

/// Upper bound on requested coroutine stack size so platform page-rounding
/// arithmetic in `corosensei::stack::DefaultStack::new` can never overflow.
const MAX_STACK_BYTES: usize = isize::MAX as usize;

/// Maximum number of `DEFAULT_STACK_BYTES` stacks cached per scheduler thread.
const DEFAULT_STACK_POOL_CAP: usize = 8;

thread_local! {
    // Inline fixed-size array so the thread-local cache never retains a heap
    // `Vec` allocation charged to whichever VM first recycled a stack on this thread.
    static DEFAULT_STACK_POOL: RefCell<[Option<DefaultStack>; DEFAULT_STACK_POOL_CAP]> =
        const { RefCell::new([const { None }; DEFAULT_STACK_POOL_CAP]) };
}

fn take_or_alloc_stack(stack_bytes: usize) -> std::io::Result<DefaultStack> {
    if stack_bytes == DEFAULT_STACK_BYTES
        && let Some(stack) = DEFAULT_STACK_POOL
            .with(|pool| pool.borrow_mut().iter_mut().rev().find_map(Option::take))
    {
        return Ok(stack);
    }
    DefaultStack::new(stack_bytes)
}

fn recycle_stack(stack_bytes: usize, stack: DefaultStack) {
    if stack_bytes != DEFAULT_STACK_BYTES {
        drop(stack);
        return;
    }
    let _ = DEFAULT_STACK_POOL.try_with(|pool| {
        if let Ok(mut pool) = pool.try_borrow_mut()
            && let Some(slot) = pool.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(stack);
        }
    });
}

/// Host VM context installed once before a [`PinnedCoroutine`]'s first step.
#[derive(Clone)]
pub struct FiberHostContext {
    /// Identity of the VM that hosts this fiber.
    pub vm_id: u64,
    /// Immediate `RawWord` PID of this fiber actor.
    pub raw_pid: RawWord,
    /// Process-bound `CoreResourceOwner` capability.
    pub resource_owner: CoreResourceOwner,
    /// VM atom table.
    pub atoms: Arc<AtomTable>,
    /// VM shared cold resource table.
    pub resources: Arc<SharedColdResourceTable>,
    /// VM node identity table.
    pub nodes: Arc<NodeIdentityTable>,
    /// Local node atom.
    pub local_node: Atom,
    /// The local node's live creation; it changes when the node registers
    /// with EPMD, so every pid, port and reference reads it at use.
    pub creation: Arc<std::sync::atomic::AtomicU32>,
    /// Whether the `.beam` execution engine is enabled on this VM.
    pub beam_enabled: bool,
    /// Optional host timer provider (`send_after`, `start_timer`, `read_timer`, `cancel_timer`).
    pub timers: Option<Arc<dyn FiberTimerProvider>>,
    /// Optional host OS-signal trapping (`Fiber::trap_signal`).
    pub signals: Option<Arc<dyn FiberSignalTrapper>>,
}

/// Host hook trapping OS signals for a fiber's process on a VM that owns them.
pub trait FiberSignalTrapper: Send + Sync {
    /// Traps `signal` for `pid` until it exits; each occurrence arrives as a
    /// signal delivery.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_resources::os_signal::SetError`] when the VM does not own the
    /// signals or cannot trap `signal`.
    fn trap_signal(
        &self,
        pid: RawWord,
        signal: dreamvm_resources::os_signal::OsSignal,
    ) -> Result<(), dreamvm_resources::os_signal::SetError>;
}

impl FiberHostContext {
    /// The local node's creation now.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.creation.load(std::sync::atomic::Ordering::Acquire)
    }
}

impl std::fmt::Debug for FiberHostContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FiberHostContext")
            .field("raw_pid", &self.raw_pid)
            .field("local_node", &self.local_node)
            .field("beam_enabled", &self.beam_enabled)
            .finish_non_exhaustive()
    }
}

/// Accepted exit-reason types for [`ProcessExit::stop`] and [`ProcessExit::shutdown_with`].
pub trait IntoProcessExitReason {
    /// Convert into an exit reason atom name.
    fn into_process_exit_reason(self) -> String;
}

impl IntoProcessExitReason for &str {
    fn into_process_exit_reason(self) -> String {
        self.to_owned()
    }
}

impl IntoProcessExitReason for String {
    fn into_process_exit_reason(self) -> String {
        self
    }
}

impl IntoProcessExitReason for Atom {
    fn into_process_exit_reason(self) -> String {
        self.as_str().to_owned()
    }
}

impl IntoProcessExitReason for &Atom {
    fn into_process_exit_reason(self) -> String {
        self.as_str().to_owned()
    }
}

/// Converts an [`OwnedTerm`](dreamvm_nif::core_codec::OwnedTerm) exit reason
/// into an atom name; non-atom terms map to `"stopped"`.
impl IntoProcessExitReason for dreamvm_nif::core_codec::OwnedTerm {
    fn into_process_exit_reason(self) -> String {
        self.as_atom()
            .map(|a| a.as_str().to_owned())
            .unwrap_or_else(|| "stopped".to_owned())
    }
}

/// Explicit exit reason returned by a process body (`Err(ProcessExit)`).
///
/// OTP recognises three graceful exit reasons that do not trigger `transient`
/// supervisor restarts: `:normal`, bare `:shutdown`, and `{:shutdown, Detail}`.
/// Use [`ProcessExit::normal`], [`ProcessExit::shutdown`], and
/// [`ProcessExit::shutdown_with`] respectively.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub struct ProcessExit {
    /// Canonical exit reason atom name (`"normal"`, `"shutdown"`, or a custom
    /// stop reason). When [`shutdown_detail`](Self::shutdown_detail) is `Some`,
    /// this is always `"shutdown"`.
    pub reason_atom: String,
    /// When present, the exit reason is `{shutdown, detail}` rather than a
    /// bare atom. OTP supervisors treat this as a graceful (non-restartable)
    /// shutdown.
    shutdown_detail: Option<String>,
}

impl std::fmt::Display for ProcessExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.shutdown_detail {
            Some(detail) => write!(f, "process exited with reason '{{shutdown, {detail}}}'"),
            None => write!(f, "process exited with reason '{}'", self.reason_atom),
        }
    }
}

impl ProcessExit {
    /// Normal OTP process exit (`:normal`).
    #[must_use]
    pub fn normal() -> Self {
        Self {
            reason_atom: "normal".to_owned(),
            shutdown_detail: None,
        }
    }

    /// Bare orderly OTP shutdown exit (`:shutdown`).
    #[must_use]
    pub fn shutdown() -> Self {
        Self {
            reason_atom: "shutdown".to_owned(),
            shutdown_detail: None,
        }
    }

    /// Orderly OTP shutdown with a detail reason (`{:shutdown, detail}`).
    ///
    /// OTP supervisors treat `{shutdown, _}` as a graceful exit that does not
    /// trigger `transient` restarts. Empty detail and the detail `"shutdown"`
    /// are preserved. Detail beyond the 255-character atom limit is a UTF-8
    /// binary.
    #[must_use]
    pub fn shutdown_with(detail: impl IntoProcessExitReason) -> Self {
        Self {
            reason_atom: "shutdown".to_owned(),
            shutdown_detail: Some(detail.into_process_exit_reason()),
        }
    }

    /// Stop with an explicit atom reason (`&str`, `String`, `Atom`, or `OwnedTerm`).
    ///
    /// Whether the exit is abnormal follows the reason; `normal` and `shutdown`
    /// are not. A process body's exit reason is always an atom name; a non-atom
    /// `OwnedTerm` maps to `"stopped"`.
    #[must_use]
    pub fn stop(reason: impl IntoProcessExitReason) -> Self {
        Self {
            reason_atom: reason.into_process_exit_reason(),
            shutdown_detail: None,
        }
    }

    /// Whether this exit is graceful (`normal`, `shutdown`, or `{shutdown, _}`).
    #[must_use]
    pub fn is_graceful(&self) -> bool {
        matches!(self.reason_atom.as_str(), "normal" | "shutdown")
    }

    /// The shutdown detail, if this is a `{shutdown, detail}` exit.
    #[must_use]
    pub fn shutdown_detail(&self) -> Option<&str> {
        self.shutdown_detail.as_deref()
    }
}

impl From<&str> for ProcessExit {
    fn from(s: &str) -> Self {
        Self::stop(s)
    }
}

impl From<String> for ProcessExit {
    fn from(s: String) -> Self {
        Self::stop(s)
    }
}

impl From<Atom> for ProcessExit {
    fn from(a: Atom) -> Self {
        Self::stop(a.as_str())
    }
}

/// Terminal outcome of a completed [`PinnedCoroutine`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FiberTerminal {
    /// Body returned `Ok(())` or `Err(ProcessExit::normal())`.
    Normal,
    /// Body returned `Err(ProcessExit)` with a non-normal reason.
    /// `shutdown_detail` is `Some` when the exit is `{shutdown, detail}`.
    Stopped {
        /// The exit reason atom (e.g. `"shutdown"`, `"killed"`).
        reason: String,
        /// When `Some`, the exit is `{shutdown, detail}`, not a bare atom.
        shutdown_detail: Option<String>,
    },
    /// Body panicked or violated the yield protocol; carries bounded panic text.
    Panicked(String),
}

/// Outcome of a single [`PinnedCoroutine::step`] invocation.
#[derive(Debug)]
pub enum FiberStepOutcome {
    /// Fiber recorded `desire` and cooperatively suspended its stack.
    Yielded(Box<FiberDesire>),
    /// Fiber finished with `terminal`.
    Completed(FiberTerminal),
}

/// Construction parameters for [`PinnedCoroutine::from_body`].
#[derive(Debug, Clone)]
pub struct FiberBuild {
    /// Diagnostic label used in thread-pinning assertions.
    pub label: String,
    /// Requested coroutine stack size in bytes (defaults to [`DEFAULT_STACK_BYTES`],
    /// clamped up to at least 64 KiB by [`PinnedCoroutine::from_body`]).
    pub stack_bytes: usize,
}

impl Default for FiberBuild {
    fn default() -> Self {
        Self {
            label: "fiber".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
        }
    }
}

/// Scheduler-pinned stackful coroutine (`ADR 0033`).
pub struct PinnedCoroutine {
    coroutine: Option<Coroutine<(), (), FiberTerminal>>,
    stack_bytes: usize,
    pinned_to: Option<ThreadId>,
    label: String,
    host_slot: Arc<OnceLock<FiberHostContext>>,
}

// SAFETY: See module-level safety proof (`ADR 0033`). Unstarted coroutines carry
// only `Send + 'static` captures; `check_pinned_thread` plus the commit-after-
// install pin in `step` enforce single-thread execution in release builds once
// started; wrong-thread `Drop` leaks the stack rather than running
// thread-affine destructors off-thread.
unsafe impl Send for PinnedCoroutine {}

const _: () = {
    const fn assert_unpin<T: Unpin>() {}
    assert_unpin::<PinnedCoroutine>();
};

fn drop_panic_payload(payload: Box<dyn std::any::Any + Send>) {
    let mut current = payload;
    for _ in 0..2 {
        match std::panic::catch_unwind(AssertUnwindSafe(|| drop(current))) {
            Ok(()) => return,
            Err(next) => current = next,
        }
    }
    std::mem::forget(current);
}

fn take_installed_host(slot: &OnceLock<FiberHostContext>) -> FiberHostContext {
    slot.get()
        .expect("PinnedCoroutine::step verified FiberHostContext before first resume")
        .clone()
}

impl PinnedCoroutine {
    /// Construct a stackful coroutine from a straight-line [`Fiber`] closure.
    ///
    /// Requests smaller than 64 KiB are raised to 64 KiB; requests exceeding the
    /// addressable range fail with [`std::io::ErrorKind::InvalidInput`].
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if `build.stack_bytes` is out of range or OS
    /// stack mapping allocation fails.
    pub fn from_body<F>(build: FiberBuild, body: F) -> std::io::Result<Self>
    where
        F: FnOnce(&mut Fiber<'_>) -> Result<(), ProcessExit> + Send + 'static,
    {
        Self::from_owned_body(build, move |mut fiber| body(&mut fiber))
    }

    /// Construct a stackful coroutine from a closure taking [`Fiber`] by value.
    ///
    /// Requests smaller than 64 KiB are raised to 64 KiB; requests exceeding the
    /// addressable range fail with [`std::io::ErrorKind::InvalidInput`].
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if `build.stack_bytes` is out of range or OS
    /// stack mapping allocation fails.
    pub fn from_owned_body<F>(build: FiberBuild, body: F) -> std::io::Result<Self>
    where
        F: FnOnce(Fiber<'_>) -> Result<(), ProcessExit> + Send + 'static,
    {
        if build.stack_bytes > MAX_STACK_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "fiber stack size exceeds addressable range",
            ));
        }
        let stack_bytes = build.stack_bytes.max(MIN_STACK_BYTES);
        let stack = take_or_alloc_stack(stack_bytes)?;
        let host_slot = Arc::new(OnceLock::<FiberHostContext>::new());
        let body_host_slot = Arc::clone(&host_slot);
        let coroutine = Coroutine::with_stack(stack, move |yielder, ()| {
            let first = channel::take_resume();
            debug_assert!(matches!(first, FiberResume::Start));
            let host = take_installed_host(&body_host_slot);
            let fiber = Fiber::new(yielder, host);
            match body(fiber) {
                Ok(()) => FiberTerminal::Normal,
                Err(exit) if exit.reason_atom == "normal" => FiberTerminal::Normal,
                Err(exit) => match Atom::from_utf8(exit.reason_atom.as_bytes()) {
                    Ok(_) => FiberTerminal::Stopped {
                        reason: exit.reason_atom,
                        shutdown_detail: exit.shutdown_detail,
                    },
                    Err(_) => {
                        let msg = format!(
                            "invalid fiber exit reason atom ({} chars): {}",
                            exit.reason_atom.chars().count(),
                            exit.reason_atom,
                        );
                        let bounded = dreamvm_resources::native_panic::truncate_panic_message(&msg)
                            .to_owned();
                        FiberTerminal::Panicked(bounded)
                    }
                },
            }
        });
        Ok(Self {
            coroutine: Some(coroutine),
            stack_bytes,
            pinned_to: None,
            label: build.label,
            host_slot,
        })
    }

    /// Install the [`FiberHostContext`] before the first [`Self::step`].
    ///
    /// The first call wins; subsequent calls leave the initial context in place
    /// and discard the new value.
    pub fn set_host_context(&self, ctx: FiberHostContext) {
        let _ = self.host_slot.set(ctx);
    }

    /// Returns `true` if [`Self::set_host_context`] has already been called.
    #[must_use]
    pub fn has_host_context(&self) -> bool {
        self.host_slot.get().is_some()
    }

    #[inline]
    fn check_pinned_thread(&self, site: &str) -> ThreadId {
        let here = std::thread::current().id();
        if let Some(pinned) = self.pinned_to {
            assert!(
                pinned == here,
                "fiber '{}' {} on thread {:?} but is pinned to {:?}",
                self.label,
                site,
                here,
                pinned,
            );
        }
        here
    }

    /// Finalize and recycle the coroutine stack on its owning thread (or for an
    /// unstarted coroutine). Leaves `self.coroutine` empty.
    ///
    /// Recycling is intentionally skipped when a capture destructor panics
    /// during the unstarted cancellation unwind: the coroutine is then leaked
    /// via `mem::forget` (see the unstarted branch below) rather than risk a
    /// second drop of the initial closure.
    fn retire_on_pinned_thread(&mut self) {
        let Some(mut coroutine) = self.coroutine.take() else {
            return;
        };

        if !coroutine.started() {
            // Marked caught-dispatch region: a capture destructor panic
            // during this cancellation unwind is contained below, so the
            // daemon panic hook must not take the real-crash path.
            {
                let _caught = dreamvm_resources::native_panic::CaughtDispatch::new();
                if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    coroutine.force_unwind();
                })) {
                    drop_panic_payload(payload);
                }
            }
            if coroutine.done() {
                recycle_stack(self.stack_bytes, coroutine.into_stack());
            } else {
                // `corosensei` clears `stack_ptr` only after dropping the initial
                // closure succeeds; forgetting avoids a second drop of that closure.
                std::mem::forget(coroutine);
            }
            return;
        }
        if coroutine.done() {
            recycle_stack(self.stack_bytes, coroutine.into_stack());
            return;
        }

        // Same-thread cancellation unwind: hide any outer ambient channel and
        // reset the teardown verb counter so `Fiber` park points observe
        // cancellation cleanly and recycle `DefaultStack`.
        let _guard = channel::enter_teardown();

        // Marked caught-dispatch region: a panic from the stack's destructors
        // during this cancellation resume is contained below, so the daemon
        // panic hook must not take the real-crash path.
        {
            let _caught = dreamvm_resources::native_panic::CaughtDispatch::new();
            if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let result = coroutine.resume(());
                drop(result);
            })) {
                drop_panic_payload(payload);
            }
        }

        if !coroutine.done() {
            std::mem::forget(coroutine);
        } else {
            recycle_stack(self.stack_bytes, coroutine.into_stack());
        }
    }

    /// Resume the coroutine for one cooperative step on its pinned scheduler thread.
    ///
    /// When this method returns [`FiberStepOutcome::Completed`], the coroutine is
    /// already finalized and its stack has been retired on the owning thread.
    ///
    /// # Panics
    ///
    /// Panics if [`Self::set_host_context`] was not called before the first step,
    /// if the coroutine has already completed, if the first step supplies a
    /// [`FiberResume`] variant other than [`FiberResume::Start`], if called from
    /// a thread other than the thread that first stepped this fiber, or if
    /// another fiber channel is already installed on the current thread.
    pub fn step(&mut self, resume: FiberResume) -> FiberStepOutcome {
        assert!(
            self.host_slot.get().is_some(),
            "FiberHostContext must be set before stepping PinnedCoroutine"
        );
        assert!(
            self.coroutine.is_some(),
            "cannot step a completed PinnedCoroutine"
        );
        if self.pinned_to.is_none() {
            assert!(
                matches!(resume, FiberResume::Start),
                "first PinnedCoroutine::step must supply FiberResume::Start, got {resume:?}"
            );
        }
        let here = self.check_pinned_thread("stepped");

        channel::install(resume);
        if self.pinned_to.is_none() {
            self.pinned_to = Some(here);
        }
        // Marked caught-dispatch region: a fiber body panic during this
        // resume is contained into `FiberTerminal::Panicked` below, so the
        // daemon panic hook must not take the real-crash path.
        let resumed = {
            let _caught = dreamvm_resources::native_panic::CaughtDispatch::new();
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                self.coroutine
                    .as_mut()
                    .expect("live PinnedCoroutine retains its coroutine")
                    .resume(())
            }))
        };
        let desire = channel::take_down();

        match resumed {
            Ok(CoroutineResult::Yield(())) => match desire {
                Some(d) => FiberStepOutcome::Yielded(Box::new(d)),
                None => {
                    self.retire_on_pinned_thread();
                    FiberStepOutcome::Completed(FiberTerminal::Panicked(
                        "fiber suspended without a park desire".to_owned(),
                    ))
                }
            },
            Ok(CoroutineResult::Return(terminal)) => {
                self.retire_on_pinned_thread();
                FiberStepOutcome::Completed(terminal)
            }
            Err(payload) => {
                self.retire_on_pinned_thread();
                let raw_msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                let bounded =
                    dreamvm_resources::native_panic::truncate_panic_message(raw_msg).to_owned();
                // Marked caught-dispatch region: a panic from the payload's
                // own destructor while dropping it is contained inside
                // `drop_panic_payload`, so the daemon panic hook must not
                // take the real-crash path.
                {
                    let _caught = dreamvm_resources::native_panic::CaughtDispatch::new();
                    drop_panic_payload(payload);
                }
                FiberStepOutcome::Completed(FiberTerminal::Panicked(bounded))
            }
        }
    }
}

impl Drop for PinnedCoroutine {
    fn drop(&mut self) {
        if self.coroutine.is_none() {
            return;
        }

        // Wrong-thread drop containment (`ADR 0033`): never run `!Send` stack
        // destructors on a foreign thread.
        if let Some(pinned) = self.pinned_to
            && pinned != std::thread::current().id()
        {
            if let Some(coroutine) = self.coroutine.take() {
                std::mem::forget(coroutine);
            }
            return;
        }

        self.retire_on_pinned_thread();
    }
}

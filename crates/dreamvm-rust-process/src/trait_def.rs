//! The synchronous callback implemented by a Rust-backed DREAM process.

use dreamvm_process::PendingMessageTracker;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

/// Whether a native host has finished its VM-side exit callback.
#[must_use = "a deferred exit must keep the resident until its completion effect"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDisposition {
    /// The scheduler may remove the process immediately.
    Immediate,
    /// The host will queue a completion effect after asynchronous cleanup.
    Deferred,
}

// ---------------------------------------------------------------------------
// RustProcess
// ---------------------------------------------------------------------------

/// A Rust struct that participates in the BEAM actor model as a process.
///
/// Implementors receive messages from their mailbox via `handle_message` and
/// return zero or more reply terms. The host (`RustProcessHost`) drives the
/// trait and integrates with scheduler-owned resident lifecycle.
///
/// # BEAM analogy
///
/// The closest OTP equivalent is a scheduled NIF (`enif_schedule_nif`) or a
/// port driver's `output` callback: a Rust function called by the VM when a
/// message arrives, with access to a term heap for producing results.
/// `RustProcess` is simpler: it has no C ABI and does not schedule sub-tasks;
/// it just consumes messages.
///
/// # Bounds
///
/// - `Send + Sync`: the host may be moved to a scheduler thread, and the
///   `Resource<T>` wrapper requires `Sync` so that `ResourceRef` clones
///   held by multiple processes can coexist safely.
/// - `'static`: no borrows from the call stack.
///
/// # Scope
///
/// The trait deliberately exposes no scheduler handle or peer-send operation.
/// It receives a message, may mutate its state, and returns terms to its
/// driver. Higher-level process homes provide async waits, timers, links,
/// monitors, and typed messaging through a context object.
pub trait RustProcess: Send + Sync + 'static {
    /// Generation-local accounting for messages this implementation forwards
    /// to another execution home.
    ///
    /// Synchronous implementations use the default `None`: receiving in
    /// `handle_message` completes the work. Channel-backed bridges return a
    /// tracker and wrap each forwarded value with its pending envelope so VM
    /// queue limits and introspection continue to see the message until the
    /// body receives it.
    #[doc(hidden)]
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        None
    }

    /// Called once per message delivered to this process's mailbox.
    ///
    /// `msg` is the arriving term. The return value is a (possibly empty)
    /// list of reply terms; the host enqueues each reply into the indicated
    /// target mailbox (see `RustProcessHost::drive`).
    ///
    /// # Contract
    ///
    /// - Should not panic, but a panic is *contained*: the drive site catches
    ///   it and terminates this process with an abnormal `rust_panic` exit
    ///   (propagated to links and monitors, same as an un-trapped exit in BEAM).
    ///   It never unwinds into the driving scheduler thread or takes the VM
    ///   down. See `RustProcessHost::drive`.
    /// - Must not perform blocking I/O on the caller thread unless the caller
    ///   is known to be async-aware (for example a `tokio::spawn` context).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, msg: Term) -> Vec<Term>;

    /// Consume one selected mailbox owner and return independently owned
    /// replies.
    ///
    /// This callback is deliberately separate from the legacy `Term` method.
    /// A selected host never reconstructs a process-affine term or retains a
    /// resident heap borrow while Rust code runs.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm>;

    /// Called immediately before a VM-side exit tears this native process
    /// down.
    ///
    /// `reason` is the exact BEAM exit-reason term resident teardown uses for
    /// link and monitor propagation. Most native processes need no lifecycle
    /// callback, so the default is a no-op. Hosted behaviours use this hook to
    /// deliver the reason to their asynchronous drive task before the resource
    /// is closed. Return [`ExitDisposition::Deferred`] only when that task will
    /// queue an exit-completion effect after its cleanup has finished.
    /// Untrappable kill and contained-panic teardown may ignore the disposition
    /// and remove the process immediately.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_exit(&mut self, _reason: Term) -> ExitDisposition {
        ExitDisposition::Immediate
    }

    /// Consume one selected VM-side exit reason without exposing a resident
    /// heap view or cloning its graph.
    ///
    /// This is the selected term-kernel counterpart of [`Self::handle_exit`].
    /// Implementations which forward terminal work to another execution home
    /// move the owner into that home and return [`ExitDisposition::Deferred`].
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    fn handle_exit_owned(&mut self, _reason: OwnedTerm) -> ExitDisposition {
        ExitDisposition::Immediate
    }
}

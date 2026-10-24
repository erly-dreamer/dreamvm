//! The synchronous callback implemented by a Rust-backed DREAM process.

use dreamvm_process::PendingMessageTracker;
use dreamvm_term::OwnedTerm;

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
/// Implementors receive messages from their mailbox via `handle_message_owned`.
/// The host (`RustProcessHost`) drives the trait and integrates with
/// scheduler-owned resident lifecycle.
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
/// It receives a message and may mutate its state. Higher-level process homes
/// provide async waits, timers, links, monitors, and typed messaging through a
/// context object.
pub trait RustProcess: Send + Sync + 'static {
    /// Settle only an abandoned receive intent at the existing effect head.
    ///
    /// Demand-driven homes may acknowledge an idle cancellation tombstone
    /// here. This hook must not select mail or invoke a message callback; the
    /// retained send still owns the FIFO and its original trace preflight.
    #[doc(hidden)]
    fn service_cancelled_receive(
        &mut self,
        _residents: &mut dreamvm_process::ResidentOps<'_, '_>,
        _pid: &dreamvm_term::Pid,
    ) -> bool {
        false
    }

    /// Generation-local accounting for messages this implementation forwards
    /// to another execution home.
    ///
    /// Synchronous implementations use the default `None`: receiving in
    /// `handle_message_owned` completes the work. Channel-backed bridges return a
    /// tracker and wrap each forwarded value with its pending envelope so VM
    /// queue limits and introspection continue to see the message until the
    /// body receives it.
    #[doc(hidden)]
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        None
    }

    /// Perform one bounded receive under the resident owner.
    ///
    /// The scheduler calls this hook on initial activation and nominated
    /// resident work, not on every scheduler turn. Implementations must not
    /// depend on periodic polling when the resident has no work. Demand-driven
    /// homes nominate their existing owner service when receive intent changes
    /// and may arbitrate cancellation around this operation.
    /// Unrequested mail stays in the resident inbox. The returned message
    /// still follows the host's ordinary receive-trace settlement.
    #[doc(hidden)]
    fn take_message_owned(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_, '_>,
        pid: &dreamvm_term::Pid,
    ) -> Result<
        Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
        dreamvm_process::ResidentNativeMailboxTakeFailure,
    > {
        crate::take_native_message_with_residents(residents, pid)
    }

    /// Consume one mailbox message.
    ///
    /// The host never reconstructs a process-affine term or retains a
    /// resident heap borrow while Rust code runs.
    #[doc(hidden)]
    fn handle_message_owned(&mut self, msg: OwnedTerm);

    /// Cancel hosted work for an untrappable kill without running an exit
    /// callback. The scheduler closes the resource immediately afterward.
    #[doc(hidden)]
    fn handle_kill(&mut self) {}

    /// Cancel remaining hosted work during contained VM shutdown.
    ///
    /// The default preserves callback-free halt. A hosted implementation may
    /// defer physical close until its original task has retired, then send the
    /// existing generation-bound hosted exit completion.
    #[doc(hidden)]
    fn handle_shutdown(&mut self) -> ExitDisposition {
        ExitDisposition::Immediate
    }

    /// Called immediately before a VM-side exit tears this native process
    /// down.
    ///
    /// `reason` is the exact BEAM exit-reason term resident teardown uses for
    /// link and monitor propagation. Most native processes need no lifecycle
    /// callback, so the default is a no-op. Hosted behaviours use this hook to
    /// deliver the reason to their asynchronous drive task before the resource
    /// is closed. Return [`ExitDisposition::Deferred`] only when that task will
    /// queue an exit-completion effect after its cleanup has finished.
    /// Untrappable kill uses `handle_kill` instead. Contained-panic teardown
    /// may ignore the disposition and remove the process immediately.
    /// Consume one VM-side exit reason without exposing a resident
    /// heap view or cloning its graph.
    ///
    /// Implementations which forward terminal work to another execution home
    /// move the owner into that home and return [`ExitDisposition::Deferred`].
    #[doc(hidden)]
    fn handle_exit_owned(&mut self, _reason: OwnedTerm) -> ExitDisposition {
        ExitDisposition::Immediate
    }
}

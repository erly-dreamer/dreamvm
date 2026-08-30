//! The runtime wrapper that drives a [`RustProcess`] implementation.

use std::any::Any;
use std::panic::AssertUnwindSafe;

use dreamvm_process::ResidentOps;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ExitReason, ProcessTable};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{OwnedSeqTraceToken, ResidentNativeMailboxTakeFailure};
use dreamvm_resources::Resource;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::RustPanicMessage;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use dreamvm_term::{Pid as DreamPid, ResourceRef};

use crate::trait_def::{ExitDisposition, RustProcess};

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn closed_resource_exit_reason() -> ExitReason {
    ExitReason::Abnormal(Term::atom(
        erly_symbols::Atom::from_utf8(b"closed").expect("closed is a valid ASCII atom"),
    ))
}

/// Remove the current message from a native process mailbox and apply the
/// sequential trace-token semantics shared with bytecode `remove_message`.
///
/// The term and its three-state seq-trace token are consumed from the same
/// inbox entry. Ordinary receive tracing has already fired when the message
/// entered the mailbox. This step preserves, resets, or installs the receiver
/// token. BEAM-capable builds also emit the token-carrying receive event.
///
/// A pid from another VM, including an external pid with the same visible
/// fields, returns `None` without inspecting or consuming the local mailbox.
/// This low-level table adapter binds the same call-scoped semantic capability
/// that scheduler-hosted driving receives directly.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn take_native_message(table: &mut ProcessTable, pid: &DreamPid) -> Option<Term> {
    take_native_message_with_residents(&mut ResidentOps::bind(table, None), pid)
}

#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn take_native_message_with_residents(
    residents: &mut ResidentOps<'_>,
    pid: &DreamPid,
) -> Option<Term> {
    let (msg, token) = residents.take_native_mailbox_message(pid)?;
    #[cfg(feature = "beam")]
    dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(residents, pid, &msg, token);
    #[cfg(not(feature = "beam"))]
    match token {
        dreamvm_process::MsgToken::Undefined => {}
        dreamvm_process::MsgToken::Nil => {
            residents.reset_seq_trace_token(pid);
        }
        dreamvm_process::MsgToken::Token(token) => {
            residents.apply_inbound_seq_trace_token(pid, *token);
        }
    }
    Some(msg)
}

/// Remove one selected native message without exposing a resident word.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn take_native_message_with_residents(
    residents: &mut ResidentOps<'_>,
    pid: &DreamPid,
) -> Result<Option<(OwnedTerm, Option<OwnedSeqTraceToken>)>, ResidentNativeMailboxTakeFailure> {
    residents.take_native_mailbox_message_owned(pid)
}

// ---------------------------------------------------------------------------
// RustProcessHost
// ---------------------------------------------------------------------------

/// Drives a `RustProcess` implementation.
///
/// `RustProcessHost` owns the `Resource<T>` wrapping the `RustProcess` state.
/// The resource wrapper means `ForceCloseResourceDropHook` (from `dreamvm-gc`)
/// fires when the process exits, deterministically dropping `T` via
/// `Resource::close` / `ErasedResource::force_close`.
///
/// # Driving
///
/// Call `drive(&mut table)` to flush all pending messages from the process's
/// mailbox through `RustProcess::handle_message`. Any reply terms returned
/// by `handle_message` are accumulated and returned to the caller.
///
/// # Exit
///
/// Call `exit(&mut table)` to mark the process as `Exited`, force-close the
/// resource (dropping `T` immediately), and remove the process from the table.
/// Closing is idempotent, so the `Drop` safety net can repeat it harmlessly.
///
/// # Process identity
///
/// `RustProcessHost` is parameterised on the concrete `RustProcess` type `T`.
/// The process appears in `ProcessTable` with a normal VM-owned pid; other
/// processes can send messages to it via `ProcessTable::send`. The host retains
/// the VM-bound wrapper and rejects attempts to drive or exit it through a
/// different VM's table.
pub struct RustProcessHost<T: RustProcess> {
    /// The provenance-bearing PID allocated at spawn time.
    pid: DreamPid,
    /// The `RustProcess` impl wrapped in a `Resource<T>` for GC-hook tracking.
    ///
    /// `Resource<T>` holds the implementation inside a `Mutex<Option<T>>`.
    /// Message dispatch borrows `&mut T` through `Resource::with_value_mut` for
    /// the duration of `handle_message`.
    resource: Resource<T>,
    /// Removed selected message whose receive event must publish first.
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_selected_message: Option<OwnedTerm>,
}

impl<T: RustProcess> Drop for RustProcessHost<T> {
    /// Safety-net close: if the host is dropped without an explicit `exit()`
    /// call (for example during exception unwinding), force-close the
    /// underlying `Resource<T>` so that any held NIF resources release and
    /// `T::drop` runs.
    ///
    /// The process-table entry is not cleaned up here; that requires a
    /// `&mut ProcessTable`, which is unavailable in a `Drop` impl. Callers
    /// must call `host.exit(&mut table)` for a clean exit (link propagation,
    /// monitor DOWN delivery, table removal). This `Drop` is a last-resort
    /// safety net for unwind paths only.
    fn drop(&mut self) {
        // `Resource::as_resource_ref()` produces a `ResourceRef` that shares
        // the same `Arc`. `ResourceRef::close(&self)` calls `force_close` on
        // the erased inner, which is idempotent: if `exit()` already closed it,
        // this is a no-op.
        self.resource.as_resource_ref().close();
    }
}

/// Rootless selected reason the scheduler materializes during owner exit.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RustHostFatalExit {
    /// The shared Rust resource closed outside the ordinary owner exit.
    Closed,
    /// A contained callback panic with bounded immutable diagnostic text.
    RustPanic(RustPanicMessage),
}

/// One selected token-carrying receive event awaiting scheduler settlement.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedNativeReceiveTrace {
    message: OwnedTerm,
    token: OwnedSeqTraceToken,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeReceiveTrace {
    /// Consume the two immutable roles without exposing a resident word.
    #[doc(hidden)]
    pub fn into_parts(self) -> (OwnedTerm, OwnedSeqTraceToken) {
        (self.message, self.token)
    }
}

/// Why one selected Rust host stopped its bounded drive step.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedRustProcessDriveStop {
    /// One removed message awaits receive-trace settlement before dispatch.
    ReceiveTracePending,
    /// One message completed; the scheduler may run another bounded step.
    MessageDispatched,
    /// No current mailbox message remains.
    MailboxEmpty,
    /// The exact current source was retained for a later allocation retry.
    Retry(ResidentNativeMailboxTakeFailure),
    /// The host resource reached a terminal state.
    Fatal(RustHostFatalExit),
}

/// Object-safe drive surface for a [`RustProcessHost`], erasing the concrete
/// `RustProcess` type `T`.
///
/// [`RustProcessHost<T>`] is parameterised on the impl type, so a scheduler
/// that owns a heterogeneous set of supervised hosts (the `file_server_2`
/// file host, the global name server, an io device, ...) cannot store them in
/// one collection by their concrete types. This trait is the `dyn`-safe view:
/// the scheduler holds `Box<dyn DriveRustProcess>` and calls [`Self::drive`]
/// once per slot to flush each host's mailbox through `handle_message`.
///
/// A call to a hosted OTP service first enters its ordinary process-table
/// mailbox. Driving this trait hands that envelope to the concrete host, which
/// may then forward it to its Tokio task.
pub trait DriveRustProcess: Send {
    /// The VM-owned PID of the supervised process.
    fn pid(&self) -> &DreamPid;

    /// A stable key naming the concrete `RustProcess` type this host drives.
    ///
    /// Erasing to `Box<dyn DriveRustProcess>` hides the concrete `T`. This
    /// method recovers [`std::any::type_name::<T>()`] so scheduler metrics can
    /// attribute time and reductions to the implementation type. It is a
    /// diagnostic key, not a stable application identifier.
    fn type_name(&self) -> &'static str;

    /// Flush all pending mailbox messages through the process's
    /// `handle_message` (see [`RustProcessHost::drive`]), returning the number
    /// of messages dispatched this pass.
    ///
    /// The count is the native process's *reduction work* for this drive pass:
    /// one mailbox-message dispatch is the native analog of the interpreter's
    /// per-reduction unit, so the scheduler charges it to the native drive
    /// ledger. Any reply terms a host returns inline are discarded; supervised
    /// host services reply over the `HostOp::Reply` channel the scheduler
    /// drains separately, never via an inline `handle_message` return.
    ///
    /// A panic in the host body is contained at the drive site and returned as
    /// [`DriveOutcome::fatal_exit`]. It never unwinds into the scheduler
    /// thread. The scheduler applies the reported `rust_panic` reason through
    /// its complete lifecycle policy. The capability exposes only semantic
    /// resident operations and cannot be retained beyond this call.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn drive(&mut self, residents: &mut ResidentOps<'_>) -> DriveOutcome;

    /// Dispatch at most one selected owned mailbox message.
    ///
    /// One-message steps keep receive-trace settlement allocation-free and
    /// give the scheduler an exact reduction and retry boundary.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    fn drive(&mut self, residents: &mut ResidentOps<'_>) -> DriveOutcome;

    /// Whether one removed message is held behind receive-trace settlement.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    fn has_pending_selected_message(&self) -> bool;

    /// Deliver a VM-side exit reason to the native implementation, then close
    /// its resource.
    ///
    /// The scheduler calls this while the exact reason is still available and
    /// before removing the process-table entry. Channel-backed implementations
    /// can therefore enqueue a terminal event before closing their sender. A
    /// host that moves termination work onto an asynchronous drive task returns
    /// [`ExitDisposition::Deferred`]; the task must queue the corresponding
    /// completion effect when that work finishes.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn exit(&mut self, reason: Term) -> ExitDisposition;

    /// Deliver one selected move-only exit owner to the native
    /// implementation, then close its resource.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    fn exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition;

    /// Returns `true` if the wrapped resource has been closed (the process
    /// exited). The scheduler reaps closed hosts from its drive registry.
    fn is_closed(&self) -> bool;
}

/// Work completed by one scheduler drive of a native process host.
///
/// A host reports a contained body panic instead of removing its own process
/// table entry. That leaves lifecycle teardown with the scheduler, which also
/// owns ports, ETS tables, native routes, and resource-owner registrations.
#[derive(Debug)]
pub struct DriveOutcome {
    /// Mailbox messages dispatched during this pass.
    pub messages: u32,
    /// Fatal process exit discovered while dispatching, if any.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fatal_exit: Option<ExitReason>,
    /// Token-carrying receive event for the one selected dispatched message.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub receive_trace: Option<SelectedNativeReceiveTrace>,
    /// Exact terminal disposition for this selected bounded step.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub stop: SelectedRustProcessDriveStop,
}

impl<T: RustProcess> DriveRustProcess for RustProcessHost<T> {
    fn pid(&self) -> &DreamPid {
        RustProcessHost::pid(self)
    }

    fn type_name(&self) -> &'static str {
        // `T` is `'static`, so `type_name` is a compile-time constant string.
        std::any::type_name::<T>()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn drive(&mut self, residents: &mut ResidentOps<'_>) -> DriveOutcome {
        // Discard inline replies (supervised hosts reply over HostOp::Reply);
        // keep the message count -- the reduction work the scheduler ledgers.
        let (_replies, messages, fatal_exit) =
            RustProcessHost::drive_counted_with_residents(self, residents);
        DriveOutcome {
            messages,
            fatal_exit,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive(&mut self, residents: &mut ResidentOps<'_>) -> DriveOutcome {
        let (_replies, messages, receive_trace, stop) =
            RustProcessHost::drive_selected_with_residents(self, residents);
        DriveOutcome {
            messages,
            receive_trace,
            stop,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn has_pending_selected_message(&self) -> bool {
        self.pending_selected_message.is_some()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn exit(&mut self, reason: Term) -> ExitDisposition {
        // A contained callback panic poisons and closes the resource before the
        // scheduler receives its fatal outcome. In that case there is no safe
        // value on which to run `handle_exit`; force-close remains idempotent.
        let disposition = if self.resource.is_closed() {
            ExitDisposition::Immediate
        } else {
            self.resource
                .with_value_mut(|impl_ref: &mut T| impl_ref.handle_exit(reason))
                .expect("a live scheduler host must hold an open RustProcess resource")
        };
        self.resource.as_resource_ref().close();
        disposition
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition {
        let disposition = if self.resource.is_closed() {
            ExitDisposition::Immediate
        } else {
            self.resource
                .with_value_mut(|impl_ref: &mut T| impl_ref.handle_exit_owned(reason))
                .expect("a live scheduler host must hold an open RustProcess resource")
        };
        self.resource.as_resource_ref().close();
        disposition
    }

    fn is_closed(&self) -> bool {
        self.is_resource_closed()
    }
}

impl<T: RustProcess> RustProcessHost<T> {
    /// Construct a host for a process that has already been registered in
    /// the process table.
    ///
    /// Called by `spawn_rust_process`; not intended for direct use.
    pub(crate) fn new(pid: DreamPid, resource: Resource<T>) -> Self {
        Self {
            pid,
            resource,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_message: None,
        }
    }

    /// The VM-owned PID of this process.
    pub fn pid(&self) -> &DreamPid {
        &self.pid
    }

    /// Flush all pending mailbox messages through `handle_message`.
    ///
    /// Drains the process's mailbox in arrival order using an accept-all
    /// scan. For each message, calls `RustProcess::handle_message`; the
    /// returned terms accumulate in the result `Vec`.
    ///
    /// Returns all reply terms produced across the entire drain. The caller
    /// is responsible for routing replies to their intended targets.
    ///
    /// # Panic isolation
    ///
    /// A panic inside the `RustProcess` body is caught here and converted to an
    /// abnormal exit with reason `rust_panic` rather than unwinding into the
    /// driving thread. This low-level adapter owns only a `ProcessTable`, so it
    /// completes that table lifecycle directly; scheduler composition uses
    /// [`DriveRustProcess::drive`] and performs the wider VM cleanup before
    /// removing the entry. Links receive the exit signal and monitors receive
    /// `{'DOWN', Ref, process, Pid, rust_panic}`, the same `rust_panic` reason
    /// atom the `#[bif]` macro raises when a BIF body panics. Draining stops at
    /// the panicking message; the host's resource is force-closed and the
    /// scheduler reaps it via [`DriveRustProcess::is_closed`].
    ///
    /// If the process resource was closed independently of the process-table
    /// lifecycle, driving converts that terminal state to an abnormal `closed`
    /// process exit. It never unwinds the driving thread.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn drive(&mut self, table: &mut ProcessTable) -> Vec<Term> {
        let (replies, _messages, fatal_exit) = self.drive_counted(table);
        // `RustProcessHost` is also a low-level ProcessTable adapter for users
        // that intentionally drive it without `dreamvm-sched`. There is no
        // wider VM state to clean in that shape, so finish the table lifecycle
        // here. Scheduler composition uses `DriveRustProcess::drive` above and
        // owns the complete teardown itself.
        if let Some(reason) = fatal_exit {
            table.exit_process(&self.pid, reason);
        }
        replies
    }

    /// Like [`Self::drive`], but also reports the number of mailbox messages
    /// dispatched through `handle_message` this pass.
    ///
    /// The count is the native process's reduction work for the scheduler
    /// ledger: the scheduler charges one reduction per dispatched message (the
    /// native analog of an interpreter reduction). A message is counted the
    /// moment it is pulled from the mailbox, so a message whose `handle_message`
    /// panics still counts: it did a message's worth of work before the body
    /// faulted and the process was torn down.
    ///
    /// # Panics
    ///
    /// Panics if `table` is not the `ProcessTable` this host's pid belongs to
    /// (`self.pid.local_parts(table.identity_domain())` is `None`). Callers
    /// that keep only one `ProcessTable` per VM never hit this; it fires when
    /// a host is driven against a different VM's table.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn drive_counted(
        &mut self,
        table: &mut ProcessTable,
    ) -> (Vec<Term>, u32, Option<ExitReason>) {
        self.drive_counted_with_residents(&mut ResidentOps::bind(table, None))
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn drive_counted_with_residents(
        &mut self,
        residents: &mut ResidentOps<'_>,
    ) -> (Vec<Term>, u32, Option<ExitReason>) {
        assert!(
            self.pid.local_parts(residents.identity_domain()).is_some(),
            "RustProcessHost cannot be driven through another VM's process table"
        );
        let mut replies = Vec::new();
        let mut messages: u32 = 0;
        let mut fatal_exit = None;

        // A ResourceRef can close the shared value independently of the host.
        // Detect that terminal state even with an empty mailbox so the driver
        // cannot be reaped while leaving a resident process-table zombie.
        if self.resource.is_closed() {
            return (replies, messages, Some(closed_resource_exit_reason()));
        }

        loop {
            // Drain one message from the process's mailbox.
            let Some(msg) = take_native_message_with_residents(residents, &self.pid) else {
                break;
            };
            // Charge the reduction the instant the message is pulled: a body
            // that panics below still did this message's work.
            messages = messages.saturating_add(1);

            // Dispatch through the resource's mutable borrow. The mutex is
            // held only for the callback.
            //
            // The dispatch is wrapped in `catch_unwind`: a panicking body must
            // not unwind past the drive into the scheduler thread. `AssertUnwindSafe`
            // is sound because the panic path tears the process down (the
            // resource is force-closed below), so no observer ever sees `T` in
            // the torn state a panic left behind.
            //
            // The daemon panic hook runs before this stack unwinds. Mark the
            // callback as an isolated dispatch so the hook does not emit the
            // crash dump and stderr banner reserved for a VM crash.
            let outcome = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(AssertUnwindSafe(|| {
                    self.resource
                        .with_value_mut(|impl_ref: &mut T| impl_ref.handle_message(msg))
                }))
            };

            match outcome {
                Ok(Ok(mut msg_replies)) => replies.append(&mut msg_replies),
                // A concurrent ResourceRef close can win after the pre-drive
                // check but before this borrow. Report the same process exit;
                // never unwind the scheduler thread.
                Ok(Err(_closed)) => {
                    fatal_exit = Some(closed_resource_exit_reason());
                    break;
                }
                // The body panicked: isolate it to an abnormal `rust_panic`
                // exit and stop draining this (now dead) process.
                Err(payload) => {
                    fatal_exit = Some(self.exit_on_panic(&*payload));
                    break;
                }
            }
        }

        (replies, messages, fatal_exit)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn drive_selected_with_residents(
        &mut self,
        residents: &mut ResidentOps<'_>,
    ) -> (
        Vec<OwnedTerm>,
        u32,
        Option<SelectedNativeReceiveTrace>,
        SelectedRustProcessDriveStop,
    ) {
        assert!(
            self.pid.local_parts(residents.identity_domain()).is_some(),
            "RustProcessHost cannot be driven through another VM's resident scope"
        );
        if self.resource.is_closed() {
            return (
                Vec::new(),
                0,
                None,
                SelectedRustProcessDriveStop::Fatal(RustHostFatalExit::Closed),
            );
        }
        if let Some(message) = self.pending_selected_message.take() {
            let outcome = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(AssertUnwindSafe(|| {
                    self.resource
                        .with_value_mut(|impl_ref: &mut T| impl_ref.handle_message_owned(message))
                }))
            };
            return match outcome {
                Ok(Ok(replies)) => (
                    replies,
                    0,
                    None,
                    SelectedRustProcessDriveStop::MessageDispatched,
                ),
                Ok(Err(_closed)) => (
                    Vec::new(),
                    0,
                    None,
                    SelectedRustProcessDriveStop::Fatal(RustHostFatalExit::Closed),
                ),
                Err(payload) => (
                    Vec::new(),
                    0,
                    None,
                    SelectedRustProcessDriveStop::Fatal(self.exit_on_panic_selected(&*payload)),
                ),
            };
        }
        let (message, token) = match take_native_message_with_residents(residents, &self.pid) {
            Ok(Some(message)) => message,
            Ok(None) => {
                return (
                    Vec::new(),
                    0,
                    None,
                    SelectedRustProcessDriveStop::MailboxEmpty,
                );
            }
            Err(rejection) => {
                return (
                    Vec::new(),
                    0,
                    None,
                    SelectedRustProcessDriveStop::Retry(rejection),
                );
            }
        };
        if let Some(token) = token {
            let receive_trace = SelectedNativeReceiveTrace {
                message: message.clone(),
                token,
            };
            self.pending_selected_message = Some(message);
            return (
                Vec::new(),
                1,
                Some(receive_trace),
                SelectedRustProcessDriveStop::ReceiveTracePending,
            );
        }
        let outcome = {
            let _caught = dreamvm_resources::CaughtDispatch::new();
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                self.resource
                    .with_value_mut(|impl_ref: &mut T| impl_ref.handle_message_owned(message))
            }))
        };
        match outcome {
            Ok(Ok(replies)) => (
                replies,
                1,
                None,
                SelectedRustProcessDriveStop::MessageDispatched,
            ),
            Ok(Err(_closed)) => (
                Vec::new(),
                1,
                None,
                SelectedRustProcessDriveStop::Fatal(RustHostFatalExit::Closed),
            ),
            Err(payload) => (
                Vec::new(),
                1,
                None,
                SelectedRustProcessDriveStop::Fatal(self.exit_on_panic_selected(&*payload)),
            ),
        }
    }

    /// Convert a caught `handle_message` panic into a scheduler exit outcome.
    ///
    /// Builds a `{rust_panic, Msg}` reason and force-closes the resource so
    /// `T::drop` runs now. The caller owns link/monitor propagation and table
    /// removal. `Msg` is truncated to
    /// `dreamvm_resources::MAX_PANIC_MSG_BYTES` so a runaway payload cannot bloat
    /// the exit signal every linked / monitoring process receives. The full
    /// payload is also logged loudly.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn exit_on_panic(&mut self, payload: &(dyn Any + Send)) -> ExitReason {
        let payload_str = panic_payload_str(payload);
        tracing::error!(
            pid = ?self.pid,
            payload = payload_str,
            "RustProcess body panicked; isolating to an abnormal `{{rust_panic, Msg}}` exit"
        );
        let reason = dreamvm_resources::rust_panic_reason(payload_str);
        // Idempotent with the `Drop` safety-net close: `force_close` is a no-op
        // once the inner `Option<T>` is already `None`.
        self.resource.as_resource_ref().close();
        ExitReason::Abnormal(reason)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn exit_on_panic_selected(
        &mut self,
        payload: &(dyn Any + Send),
    ) -> RustHostFatalExit {
        let payload_str = panic_payload_str(payload);
        tracing::error!(
            pid = ?self.pid,
            payload = payload_str,
            "RustProcess body panicked; isolating to a selected rust_panic exit"
        );
        let message = RustPanicMessage::new(payload_str);
        self.resource.as_resource_ref().close();
        RustHostFatalExit::RustPanic(message)
    }

    /// Exit the process: propagate exit signals to links, deliver DOWN to
    /// monitors, remove the process from the table, and force-close the
    /// resource.
    ///
    /// Delegates to `ProcessTable::exit_process` for the exit sequence (link
    /// propagation, monitor DOWN delivery, table removal), then closes the
    /// underlying `Resource<T>` so that `T::drop` runs immediately.
    ///
    /// After this call:
    /// - Linked processes have received the exit signal.
    /// - Monitor observers have received `{'DOWN', Ref, process, Pid, normal}`.
    /// - The process entry has been removed from the table.
    /// - The resource is force-closed (`T::drop` runs immediately).
    ///
    /// The resource closes at a well-defined point through the same explicit
    /// close path used when GC collects a `Repr::Resource` term.
    ///
    /// # Panics
    ///
    /// Panics if `table` is not the `ProcessTable` this host's pid belongs to
    /// (`self.pid.local_parts(table.identity_domain())` is `None`). Callers
    /// that keep only one `ProcessTable` per VM never hit this; it fires when
    /// a host is exited against a different VM's table.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn exit(self, table: &mut ProcessTable) {
        assert!(
            self.pid.local_parts(table.identity_domain()).is_some(),
            "RustProcessHost cannot exit through another VM's process table"
        );
        // Full BEAM-faithful exit: propagates to links, delivers DOWN to
        // monitors, and removes the process from the table.
        table.exit_process(&self.pid, ExitReason::Normal);

        // Force-close the resource via ResourceRef::close (takes &self) so we
        // avoid moving self.resource out of a type that has a Drop impl.
        // Idempotent: the Drop impl will call this again when self drops, but
        // force_close is a no-op once the Option<T> is already None.
        self.resource.as_resource_ref().close();
    }

    /// Returns `true` if the wrapped resource has been closed.
    ///
    /// After `exit()` this returns `true`. Any surviving `ResourceRef`
    /// clones (e.g. stored as `Repr::Resource` terms) also see
    /// `is_closed() == true`.
    pub fn is_resource_closed(&self) -> bool {
        self.resource.is_closed()
    }

    /// Produce a `ResourceRef` pointing at the `RustProcess` state.
    ///
    /// The returned `ResourceRef` can be stored in a `Repr::Resource` term
    /// and passed through the term heap. When the GC collects the last
    /// `Repr::Resource` term, `ForceCloseResourceDropHook` calls
    /// `force_close()`, dropping `T` immediately.
    ///
    /// This is the bridge between `RustProcessHost` and the GC drop-hook path.
    pub fn as_resource_ref(&self) -> ResourceRef {
        self.resource.as_resource_ref()
    }
}

/// Render a caught panic payload to a `&str` for the isolation log line. Rust
/// panic payloads are `&'static str` or `String` for the common `panic!`
/// macros; anything else logs a placeholder.
fn panic_payload_str(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>")
}

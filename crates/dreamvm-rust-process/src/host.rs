//! The runtime wrapper that drives a [`RustProcess`] implementation.

use std::any::Any;
use std::panic::AssertUnwindSafe;

use dreamvm_process::ResidentOps;
use dreamvm_process::{
    OwnedSeqTraceToken, ResidentNativeMailboxTakeFailure, ResidentNativeMailboxTakeOutcome,
};
use dreamvm_resources::Resource;
use dreamvm_resources::RustPanicMessage;
use dreamvm_term::OwnedTerm;
use dreamvm_term::{Pid as DreamPid, ResourceRef};

use crate::trait_def::{ExitDisposition, RustProcess};

/// Remove the current message from a native process mailbox and apply the
/// sequential trace-token semantics shared with bytecode `remove_message`.
///
/// The term and its three-state seq-trace token are consumed from the same
/// inbox entry. Ordinary receive tracing has already fired when the message
/// entered the mailbox. This step preserves, resets, or installs the receiver
/// token. BEAM-capable builds also emit the token-carrying receive event.
///
/// Remove one native message without exposing a resident word.
#[doc(hidden)]
pub fn take_native_message_with_residents(
    residents: &mut ResidentOps<'_, '_>,
    pid: &DreamPid,
) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<OwnedSeqTraceToken>)>> {
    residents.take_native_mailbox_message_owned(pid)
}

// ---------------------------------------------------------------------------
// RustProcessHost
// ---------------------------------------------------------------------------

/// Drives a `RustProcess` implementation.
///
/// `RustProcessHost` owns the `Resource<T>` wrapping the `RustProcess` state.
/// Closing the resource on process exit deterministically drops `T`.
///
/// # Driving
///
/// Call `drive_selected_with_residents` (or `DriveRustProcess::drive`) to flush
/// pending messages from the process's mailbox through
/// `RustProcess::handle_message_owned`.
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
    /// The `RustProcess` impl wrapped in a `Resource<T>` for lifecycle tracking.
    ///
    /// `Resource<T>` holds the implementation inside a `Mutex<Option<T>>`.
    /// Message dispatch borrows `&mut T` through `Resource::with_value_mut` for
    /// the duration of `handle_message_owned`.
    resource: Resource<T>,
    /// Removed selected message whose receive event must publish first.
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
        // Closing the typed owner reaches the same idempotent force-close
        // operation without constructing a temporary erased `ResourceRef`.
        self.resource.close();
    }
}

/// Rootless selected reason the scheduler materializes during owner exit.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RustHostFatalExit {
    /// The shared Rust resource closed outside the ordinary owner exit.
    Closed,
    /// A contained callback panic with bounded immutable diagnostic text.
    RustPanic(RustPanicMessage),
}

/// One selected token-carrying receive event awaiting scheduler settlement.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedNativeReceiveTrace {
    message: OwnedTerm,
    token: OwnedSeqTraceToken,
}

impl SelectedNativeReceiveTrace {
    /// Retain the actual consumed message and its detached sequence token.
    #[doc(hidden)]
    pub fn new(message: OwnedTerm, token: OwnedSeqTraceToken) -> Self {
        Self { message, token }
    }
    /// Consume the two immutable roles without exposing a resident word.
    #[doc(hidden)]
    pub fn into_parts(self) -> (OwnedTerm, OwnedSeqTraceToken) {
        (self.message, self.token)
    }
}

/// Why one selected Rust host stopped its bounded drive step.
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
/// when the resident has nominated work, dispatching at most one owned
/// mailbox message per call. Idle hosts are not periodically polled.
///
/// A call to a hosted OTP service first enters its ordinary process-table
/// mailbox. Driving this trait hands that envelope to the concrete host, which
/// may then forward it to its Tokio task.
pub trait DriveRustProcess: Send {
    /// Service only receive cancellation while an older send blocks callbacks.
    #[doc(hidden)]
    fn service_cancelled_receive(
        &mut self,
        _residents: &mut ResidentOps<'_, '_>,
    ) -> Result<bool, RustHostFatalExit> {
        Ok(false)
    }
    /// The VM-owned PID of the supervised process.
    fn pid(&self) -> &DreamPid;

    /// A stable key naming the concrete `RustProcess` type this host drives.
    ///
    /// Erasing to `Box<dyn DriveRustProcess>` hides the concrete `T`. This
    /// method recovers [`std::any::type_name::<T>()`] so scheduler metrics can
    /// attribute time and reductions to the implementation type. It is a
    /// diagnostic key, not a stable application identifier.
    fn type_name(&self) -> &'static str;

    /// Dispatch at most one owned mailbox message.
    ///
    /// One-message steps keep receive-trace settlement allocation-free and
    /// give the scheduler an exact reduction and retry boundary.
    #[doc(hidden)]
    fn drive(&mut self, residents: &mut ResidentOps<'_, '_>) -> DriveOutcome;

    /// Whether one removed message is held behind receive-trace settlement.
    #[doc(hidden)]
    fn has_pending_selected_message(&self) -> bool;

    /// Deliver one move-only exit owner to the native
    /// implementation, then close its resource.
    #[doc(hidden)]
    fn exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition;

    /// Cancel work without invoking an orderly exit callback.
    #[doc(hidden)]
    fn kill(&mut self) {}

    /// Cancel contained shutdown work without an orderly exit callback.
    #[doc(hidden)]
    fn shutdown(&mut self) -> ExitDisposition {
        ExitDisposition::Immediate
    }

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
    /// Physical detach work completed while preparing this native receive.
    /// This drives cooperative rescheduling and is not a BEAM reduction fee.
    pub detach_work_performed: usize,
    /// Token-carrying receive event for the one selected dispatched message.
    pub receive_trace: Option<SelectedNativeReceiveTrace>,
    /// Exact terminal disposition for this selected bounded step.
    pub stop: SelectedRustProcessDriveStop,
}

impl<T: RustProcess> DriveRustProcess for RustProcessHost<T> {
    fn service_cancelled_receive(
        &mut self,
        residents: &mut ResidentOps<'_, '_>,
    ) -> Result<bool, RustHostFatalExit> {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.resource.with_value_mut(|implementation: &mut T| {
                implementation.service_cancelled_receive(residents, &self.pid)
            })
        }));
        match outcome {
            Ok(Ok(progressed)) => Ok(progressed),
            Ok(Err(_)) => Err(RustHostFatalExit::Closed),
            Err(incident) => Err(self.exit_on_panic_selected(&*incident)),
        }
    }
    fn pid(&self) -> &DreamPid {
        RustProcessHost::pid(self)
    }

    fn type_name(&self) -> &'static str {
        // `T` is `'static`, so `type_name` is a compile-time constant string.
        std::any::type_name::<T>()
    }

    fn drive(&mut self, residents: &mut ResidentOps<'_, '_>) -> DriveOutcome {
        let (messages, detach_work_performed, receive_trace, stop) =
            RustProcessHost::drive_selected_with_residents(self, residents);
        DriveOutcome {
            messages,
            detach_work_performed,
            receive_trace,
            stop,
        }
    }

    fn has_pending_selected_message(&self) -> bool {
        self.pending_selected_message.is_some()
    }

    fn exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition {
        let disposition = if self.resource.is_closed() {
            ExitDisposition::Immediate
        } else {
            self.resource
                .with_value_mut(|impl_ref: &mut T| impl_ref.handle_exit_owned(reason))
                .expect("a live scheduler host must hold an open RustProcess resource")
        };
        self.resource.close();
        disposition
    }

    fn kill(&mut self) {
        if !self.resource.is_closed() {
            self.resource
                .with_value_mut(|impl_ref: &mut T| impl_ref.handle_kill())
                .expect("a live scheduler host holds an open RustProcess resource");
        }
        self.resource.close();
    }

    fn shutdown(&mut self) -> ExitDisposition {
        let disposition = if self.resource.is_closed() {
            ExitDisposition::Immediate
        } else {
            self.resource
                .with_value_mut(|implementation: &mut T| implementation.handle_shutdown())
                .expect("a live scheduler host holds an open RustProcess resource")
        };
        self.resource.close();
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
            pending_selected_message: None,
        }
    }

    /// The VM-owned PID of this process.
    pub fn pid(&self) -> &DreamPid {
        &self.pid
    }

    /// Dispatch one owned mailbox message, reporting its reduction work.
    ///
    /// The count is the native process's reduction work for the scheduler
    /// ledger: the scheduler charges one reduction per dispatched message (the
    /// native analog of an interpreter reduction). A message is counted the
    /// moment it is pulled from the mailbox, so a message whose `handle_message_owned`
    /// panics still counts: it did a message's worth of work before the body
    /// faulted and the process was torn down.
    ///
    /// # Panics
    ///
    /// Panics if the resident scope belongs to a different VM than this host.
    fn drive_selected_with_residents(
        &mut self,
        residents: &mut ResidentOps<'_, '_>,
    ) -> (
        u32,
        usize,
        Option<SelectedNativeReceiveTrace>,
        SelectedRustProcessDriveStop,
    ) {
        assert!(
            self.pid.local_parts(residents.identity_domain()).is_some(),
            "RustProcessHost cannot be driven through another VM's resident scope"
        );
        if self.resource.is_closed() {
            return (
                0,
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
                Ok(Ok(())) => (0, 0, None, SelectedRustProcessDriveStop::MessageDispatched),
                Ok(Err(_closed)) => (
                    0,
                    0,
                    None,
                    SelectedRustProcessDriveStop::Fatal(RustHostFatalExit::Closed),
                ),
                Err(payload) => (
                    0,
                    0,
                    None,
                    SelectedRustProcessDriveStop::Fatal(self.exit_on_panic_selected(&*payload)),
                ),
            };
        }
        let taken = {
            let _caught = dreamvm_resources::CaughtDispatch::new();
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                self.resource.with_value_mut(|implementation: &mut T| {
                    implementation.take_message_owned(residents, &self.pid)
                })
            }))
        };
        let taken = match taken {
            Ok(Ok(taken)) => taken,
            Ok(Err(_closed)) => {
                return (
                    0,
                    0,
                    None,
                    SelectedRustProcessDriveStop::Fatal(RustHostFatalExit::Closed),
                );
            }
            Err(payload) => {
                return (
                    0,
                    0,
                    None,
                    SelectedRustProcessDriveStop::Fatal(self.exit_on_panic_selected(&*payload)),
                );
            }
        };
        let detach_work_performed = taken.work_performed;
        let (message, token) = match taken.result {
            Ok(Some(message)) => message,
            Ok(None) => {
                return (
                    0,
                    detach_work_performed,
                    None,
                    SelectedRustProcessDriveStop::MailboxEmpty,
                );
            }
            Err(rejection) => {
                return (
                    0,
                    detach_work_performed,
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
                1,
                detach_work_performed,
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
            Ok(Ok(())) => (
                1,
                detach_work_performed,
                None,
                SelectedRustProcessDriveStop::MessageDispatched,
            ),
            Ok(Err(_closed)) => (
                1,
                detach_work_performed,
                None,
                SelectedRustProcessDriveStop::Fatal(RustHostFatalExit::Closed),
            ),
            Err(payload) => (
                1,
                detach_work_performed,
                None,
                SelectedRustProcessDriveStop::Fatal(self.exit_on_panic_selected(&*payload)),
            ),
        }
    }

    /// Convert a caught `handle_message_owned` panic into a scheduler exit outcome.
    ///
    /// Builds a `{rust_panic, Msg}` reason and force-closes the resource so
    /// `T::drop` runs now. The caller owns link/monitor propagation and table
    /// removal. `Msg` is truncated to
    /// `dreamvm_resources::MAX_PANIC_MSG_BYTES` so a runaway payload cannot bloat
    /// the exit signal every linked / monitoring process receives. The full
    /// payload is also logged loudly.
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
        self.resource.close();
        RustHostFatalExit::RustPanic(message)
    }

    /// Returns `true` if the wrapped resource has been closed.
    ///
    /// After scheduler exit this returns `true`. Any surviving `ResourceRef`
    /// clones (e.g. stored as `Repr::Resource` terms) also see
    /// `is_closed() == true`.
    pub fn is_resource_closed(&self) -> bool {
        self.resource.is_closed()
    }

    /// Produce a `ResourceRef` pointing at the `RustProcess` state.
    ///
    /// The scheduler can use this handle to close the host resource during
    /// owner exit. Closing drops `T` immediately and is idempotent.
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

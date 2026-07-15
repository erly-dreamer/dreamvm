//! `RustProcessHost` -- the runtime wrapper that drives a `RustProcess` impl.

use std::any::Any;
use std::panic::AssertUnwindSafe;

use dreamvm_process::{ExitReason, ProcessTable};
use dreamvm_resources::Resource;
use dreamvm_term::{ResourceRef, Term};
use erly_symbols::Pid as ErlPid;

use crate::trait_def::RustProcess;

/// Remove the current message from a native process mailbox and apply the
/// sequential trace-token semantics shared with bytecode `remove_message`.
///
/// The term and its three-state seq-trace token are consumed from the same
/// inbox entry. Ordinary receive tracing has already fired when the message
/// entered the mailbox. This step preserves, resets, or installs the receiver
/// token. BEAM-capable builds also emit the token-carrying receive event.
#[doc(hidden)]
pub fn take_native_message(table: &mut ProcessTable, pid: &ErlPid) -> Option<Term> {
    let (msg, token) = {
        let proc = table.get_mut(pid)?;
        let msg = proc.inbox.peek_current()?.clone();
        let token = proc.consume_current_msg_token();
        (msg, token)
    };
    #[cfg(feature = "beam")]
    dreamvm_bif_erlang::seq_trace::apply_native_receive_semantics(table, pid, &msg, token);
    #[cfg(not(feature = "beam"))]
    if let Some(proc) = table.get_mut(pid) {
        match token {
            dreamvm_process::MsgToken::Undefined => {}
            dreamvm_process::MsgToken::Nil => proc.reset_seq_trace_token(),
            dreamvm_process::MsgToken::Token(token) => {
                proc.apply_inbound_seq_trace_token(*token);
            }
        }
    }
    Some(msg)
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
/// ## Driving
///
/// Call `drive(&mut table)` to flush all pending messages from the process's
/// mailbox through `RustProcess::handle_message`. Any reply terms returned
/// by `handle_message` are accumulated and returned to the caller.
///
/// ## Exit
///
/// Call `exit(&mut table)` to mark the process as `Exited`, force-close the
/// resource (dropping `T` immediately), and remove the process from the table.
/// This fires the drop hook by construction -- post-mortem #9.
///
/// ## Process identity
///
/// `RustProcessHost` is parameterised on the concrete `RustProcess` type `T`.
/// The process appears in `ProcessTable` with a normal `ErlPid`; other
/// processes can send messages to it via `ProcessTable::send`.
pub struct RustProcessHost<T: RustProcess> {
    /// The canonical PID allocated at spawn time.
    pid: ErlPid,
    /// The `RustProcess` impl wrapped in a `Resource<T>` for GC-hook tracking.
    ///
    /// `Resource<T>` holds the impl inside a `Mutex<Option<T>>`. Message
    /// dispatch uses `Resource::with_value_mut` (added at B2) to obtain a
    /// `&mut T` borrow for calling `handle_message`. The Mutex is uncontended
    /// at v0.4 because no clones of this resource circulate on the term heap
    /// (no BIF yet creates `Repr::Resource` terms pointing at a `RustProcess`
    /// impl; the resource is used purely for GC-hook coverage per post-mortem
    /// #9).
    resource: Resource<T>,
}

impl<T: RustProcess> Drop for RustProcessHost<T> {
    /// Safety-net close: if the host is dropped without an explicit `exit()`
    /// call (e.g. during exception-unwind), force-close the underlying
    /// `Resource<T>` so that any held NIF resources release and `T::drop`
    /// runs.
    ///
    /// The process-table entry is NOT cleaned up here -- that requires a
    /// `&mut ProcessTable` which is unavailable in a `Drop` impl. Callers must
    /// call `host.exit(&mut table)` for a clean BEAM-faithful exit (link
    /// propagation, monitor DOWN delivery, table removal). This `Drop` is a
    /// last-resort safety net for unwind paths only.
    fn drop(&mut self) {
        // `Resource::as_resource_ref()` produces a `ResourceRef` that shares
        // the same `Arc`. `ResourceRef::close(&self)` calls `force_close` on
        // the erased inner, which is idempotent: if `exit()` already closed it,
        // this is a no-op.
        self.resource.as_resource_ref().close();
    }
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
/// The mailbox forwarding is the missing half of the ADR 0015 host seam: a
/// DREAM caller's `gen_server:call(file_server_2, Req)` enqueues a
/// `'$gen_call'` envelope into the supervised host's `ProcessTable` mailbox,
/// and this drive call is what hands that envelope to the host (the
/// `SupervisedFileHost` forwards it to its tokio drive task). Without a
/// per-slot driver the envelope sits in the mailbox forever and the caller
/// hangs -- which is why nothing booted `file_server_2` end-to-end before this
/// seam landed.
pub trait DriveRustProcess: Send {
    /// The canonical PID of the supervised process.
    fn pid(&self) -> &ErlPid;

    /// A stable key naming the concrete `RustProcess` type this host drives.
    ///
    /// The scheduler's R3 drive instrumentation attributes timing and
    /// reductions PER TYPE, and the observability tier's future watchdog names
    /// a native TYPE (not just a pid) on a long schedule
    /// (`docs/rust-interop/08-observability.md`, `native_info`'s `type` key).
    /// Erasing to `Box<dyn DriveRustProcess>` throws away the concrete `T`, so
    /// this method is how the drive path recovers it: the impl returns
    /// [`std::any::type_name::<T>()`], a `&'static str` that is stable for the
    /// process's lifetime and costs nothing to produce (a compile-time
    /// constant). It is a diagnostic key, not a human-facing atom -- the E3
    /// surfaces refine the presentation.
    fn type_name(&self) -> &'static str;

    /// Flush all pending mailbox messages through the process's
    /// `handle_message` (see [`RustProcessHost::drive`]), returning the number
    /// of messages dispatched this pass.
    ///
    /// The count is the native process's *reduction work* for this drive pass:
    /// one mailbox-message dispatch is the native analog of the interpreter's
    /// per-reduction unit, so the scheduler charges it against the R3 drive
    /// ledger (feeding the later in-slot yield decision). Any reply terms a
    /// host returns inline are discarded: supervised erly hosts reply via the
    /// `HostOp::Reply` channel the scheduler drains separately, never via an
    /// inline `handle_message` return.
    ///
    /// A panic in the host body is contained at the drive site and returned as
    /// [`DriveOutcome::fatal_exit`]. It never unwinds into the scheduler
    /// thread. The scheduler applies the reported `rust_panic` reason through
    /// its complete lifecycle policy.
    fn drive(&mut self, table: &mut ProcessTable) -> DriveOutcome;

    /// Deliver a fatal VM-side exit reason to the native implementation, then
    /// close its resource.
    ///
    /// The scheduler calls this while the exact reason is still available and
    /// before removing the process-table entry. Channel-backed implementations
    /// can therefore enqueue a terminal event before closing their sender.
    fn exit(&mut self, reason: Term);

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
    pub fatal_exit: Option<ExitReason>,
}

impl<T: RustProcess> DriveRustProcess for RustProcessHost<T> {
    fn pid(&self) -> &ErlPid {
        RustProcessHost::pid(self)
    }

    fn type_name(&self) -> &'static str {
        // `T` is `'static`, so `type_name` is a compile-time constant string.
        std::any::type_name::<T>()
    }

    fn drive(&mut self, table: &mut ProcessTable) -> DriveOutcome {
        // Discard inline replies (supervised hosts reply over HostOp::Reply);
        // keep the message count -- the reduction work the scheduler ledgers.
        let (_replies, messages, fatal_exit) = RustProcessHost::drive_counted(self, table);
        DriveOutcome {
            messages,
            fatal_exit,
        }
    }

    fn exit(&mut self, reason: Term) {
        // A contained callback panic poisons and closes the resource before the
        // scheduler receives its fatal outcome. In that case there is no safe
        // value on which to run `handle_exit`; force-close remains idempotent.
        if !self.resource.is_closed() {
            self.resource
                .with_value_mut(|impl_ref: &mut T| impl_ref.handle_exit(reason))
                .expect("a live scheduler host must hold an open RustProcess resource");
        }
        self.resource.as_resource_ref().close();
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
    pub(crate) fn new(pid: ErlPid, resource: Resource<T>) -> Self {
        Self { pid, resource }
    }

    /// The canonical PID of this process.
    pub fn pid(&self) -> &ErlPid {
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
    /// ## Panic isolation
    ///
    /// A panic inside the `RustProcess` body is caught here and converted to a
    /// BEAM-faithful *abnormal exit* (reason `rust_panic`) rather than being
    /// allowed to unwind into the driving thread. This low-level adapter owns
    /// only a `ProcessTable`, so it completes that table lifecycle directly;
    /// scheduler composition uses [`DriveRustProcess::drive`] and performs the
    /// wider VM cleanup before removing the entry. Links receive the exit
    /// signal and monitors receive
    /// `{'DOWN', Ref, process, Pid, rust_panic}` -- the same `rust_panic` reason
    /// atom the `#[bif]` macro raises when a BIF body panics. Draining stops at
    /// the panicking message; the host's resource is force-closed and the
    /// scheduler reaps it via [`DriveRustProcess::is_closed`].
    ///
    /// ## Panics
    ///
    /// Panics if the process's `Resource<T>` is already closed -- indicates
    /// a programming error (driving a process after `exit()` was called), not a
    /// process-body fault, so it stays fail-loud.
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
    /// The count is the native process's reduction work for the R3 drive
    /// ledger: the scheduler charges one reduction per dispatched message (the
    /// native analog of an interpreter reduction). A message is counted the
    /// moment it is pulled from the mailbox, so a message whose `handle_message`
    /// panics still counts -- it did a message's worth of work before the body
    /// faulted and the process was torn down.
    pub fn drive_counted(
        &mut self,
        table: &mut ProcessTable,
    ) -> (Vec<Term>, u32, Option<ExitReason>) {
        let mut replies = Vec::new();
        let mut messages: u32 = 0;
        let mut fatal_exit = None;

        loop {
            // Drain one message from the process's mailbox.
            let Some(msg) = take_native_message(table, &self.pid) else {
                break;
            };
            // Charge the reduction the instant the message is pulled: a body
            // that panics below still did this message's work.
            messages = messages.saturating_add(1);

            // Dispatch to the RustProcess impl via the Mutex borrow.
            // `with_value_mut` was added to Resource<T> at B2 to support
            // mutable dispatch; it holds the Mutex only for the closure
            // duration (uncontended at v0.4).
            //
            // The dispatch is wrapped in `catch_unwind`: a panicking body must
            // not unwind past the drive into the scheduler thread. `AssertUnwindSafe`
            // is sound because the panic path tears the process down (the
            // resource is force-closed below), so no observer ever sees `T` in
            // the torn state a panic left behind.
            //
            // P6: hold a `CaughtDispatch` guard across the catch. The daemon
            // panic hook runs on this thread before the stack unwinds; the guard
            // tells it this panic is being isolated, so it skips the crash dump /
            // stderr banner meant for a genuine VM crash.
            let outcome = {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                std::panic::catch_unwind(AssertUnwindSafe(|| {
                    self.resource
                        .with_value_mut(|impl_ref: &mut T| impl_ref.handle_message(msg))
                }))
            };

            match outcome {
                Ok(Ok(mut msg_replies)) => replies.append(&mut msg_replies),
                // The resource closed underneath the driver (`exit()` already
                // ran) -- a programming error, not a body panic. Stay loud.
                Ok(Err(_closed)) => {
                    panic!("RustProcessHost::drive called on a closed resource")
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

    /// Convert a caught `handle_message` panic into a scheduler exit outcome.
    ///
    /// Builds a `{rust_panic, Msg}` reason and force-closes the resource so
    /// `T::drop` runs now. The caller owns link/monitor propagation and table
    /// removal. `Msg` is truncated to
    /// `dreamvm_resources::MAX_PANIC_MSG_BYTES` so a runaway payload cannot bloat
    /// the exit signal every linked / monitoring process receives. The full
    /// payload is also logged loudly.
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

    /// Exit the process: propagate exit signals to links, deliver DOWN to
    /// monitors, remove the process from the table, and force-close the
    /// resource.
    ///
    /// Delegates to `ProcessTable::exit_process` for the BEAM-faithful exit
    /// sequence (link propagation, monitor DOWN delivery, table removal), then
    /// closes the underlying `Resource<T>` so that `T::drop` runs immediately.
    ///
    /// After this call:
    /// - Linked processes have received the exit signal.
    /// - Monitor observers have received `{'DOWN', Ref, process, Pid, normal}`.
    /// - The process entry has been removed from the table.
    /// - The resource is force-closed (`T::drop` runs immediately).
    ///
    /// This satisfies the drop-hook test requirement (post-mortem #5 / #9):
    /// the resource closes at a well-defined point, exercising the same
    /// explicit-close path that `ForceCloseResourceDropHook::on_term_dropped`
    /// calls when the GC collects a `Repr::Resource` term.
    pub fn exit(self, table: &mut ProcessTable) {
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

//! `RustProcessHost` -- the runtime wrapper that drives a `RustProcess` impl.

use dreamvm_mailbox::RecvResult;
use dreamvm_process::{ExitReason, ProcessTable};
use dreamvm_resources::Resource;
use dreamvm_term::{ResourceRef, Term};
use erly_symbols::Pid as ErlPid;

use crate::trait_def::RustProcess;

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

    /// Flush all pending mailbox messages through the process's
    /// `handle_message` (see [`RustProcessHost::drive`]).
    ///
    /// Any reply terms a host returns inline are discarded: supervised erly
    /// hosts reply via the `HostOp::Reply` channel the scheduler drains
    /// separately, never via an inline `handle_message` return. Returning
    /// `&mut self` keeps the trait object-safe while letting the impl mutate
    /// its own state.
    fn drive(&mut self, table: &mut ProcessTable);

    /// Returns `true` if the wrapped resource has been closed (the process
    /// exited). The scheduler reaps closed hosts from its drive registry.
    fn is_closed(&self) -> bool;
}

impl<T: RustProcess> DriveRustProcess for RustProcessHost<T> {
    fn pid(&self) -> &ErlPid {
        RustProcessHost::pid(self)
    }

    fn drive(&mut self, table: &mut ProcessTable) {
        // Discard inline replies: supervised hosts reply over HostOp::Reply.
        let _ = RustProcessHost::drive(self, table);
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
    /// ## Panics
    ///
    /// Panics if the process's `Resource<T>` is already closed -- indicates
    /// a programming error (driving a process after `exit()` was called).
    pub fn drive(&mut self, table: &mut ProcessTable) -> Vec<Term> {
        let mut replies = Vec::new();

        loop {
            // Drain one message from the process's mailbox.
            let msg = {
                let proc = match table.get_mut(&self.pid) {
                    Some(p) => p,
                    None => break, // process was removed externally
                };
                match proc.mailbox.try_receive(|_| true) {
                    RecvResult::Consumed(m) => m,
                    RecvResult::Suspend => break,
                }
            };

            // Dispatch to the RustProcess impl via the Mutex borrow.
            // `with_value_mut` was added to Resource<T> at B2 to support
            // mutable dispatch; it holds the Mutex only for the closure
            // duration (uncontended at v0.4).
            let mut msg_replies = self
                .resource
                .with_value_mut(|impl_ref: &mut T| impl_ref.handle_message(msg))
                .expect("RustProcessHost::drive called on a closed resource");

            replies.append(&mut msg_replies);
        }

        replies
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

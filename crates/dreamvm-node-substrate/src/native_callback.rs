//! Native callbacks into BEAM.
//!
//! A native Rust operation may need an Erlang fun or MFA result while it is in
//! progress. [`NativeCallbackHandle`] queues that apply for the scheduler and
//! returns a one-shot receiver. The applied code runs as a real BEAM process;
//! the native caller waits on its own task rather than blocking the scheduler.
//!
//! Results follow `catch` semantics: a normal return yields the value, while a
//! raise yields `{'EXIT', Reason}`. Missing or stale targets therefore arrive
//! as `undef` exits rather than Rust-side special cases.
//!
//! The handle deposits the one-shot sender in [`NativeApplyPending`] before it
//! queues the [`HostOp`](crate::HostOp). A shared token connects the scheduler's
//! result route to that sender. The handle lives in this crate so native BIF
//! crates can use it without depending upward on `dreamvm-sched`; the scheduler
//! installs the correct handle for each running slot.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::{EtfError, etf_to_dream_in_domain};
use dreamvm_term::OffHeapTerm;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::sync::oneshot;

use crate::{HostOp, HostOpSender};

/// The shared token -> one-shot-sender handoff registry backing
/// [`HostOp::ApplyMfaNative`] / [`HostOp::ApplyFunNative`].
///
/// The [`NativeCallbackHandle`] inserts a sender here before pushing the op; the
/// scheduler drain pops it back out (a one-shot sender cannot ride the
/// `Clone + Eq` `HostOp` wire enum, so `token` is the indirection) and moves it
/// into the scheduler-side result route. Shared `Arc` so the handle (which may
/// run on any tokio thread) and the scheduler thread both reach it.
pub type NativeApplyPending = Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<EtfTerm>>>>;

/// Why a native callback could not be dispatched or completed.
#[derive(Debug)]
pub enum NativeCallbackError {
    /// An argument term could not be converted into a VM term.
    ArgConversion(EtfError),
    /// The scheduler's `HostOp` channel is closed (the scheduler is gone).
    SchedulerGone,
    /// The apply was dispatched but the result channel closed before a value
    /// arrived: the applier produced an unencodable outcome, or the scheduler
    /// shut down mid-apply.
    Cancelled,
}

impl std::fmt::Display for NativeCallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ArgConversion(e) => write!(f, "native callback arg conversion failed: {e}"),
            Self::SchedulerGone => write!(f, "native callback scheduler channel closed"),
            Self::Cancelled => write!(f, "native callback result channel closed before a value"),
        }
    }
}

impl std::error::Error for NativeCallbackError {}

/// A cloneable, `Send` handle a native operation uses to apply an Erlang
/// fun/MFA on the VM and await the result. Obtain one from
/// `Scheduler::native_callback_handle` (`dreamvm-sched` re-export).
#[derive(Clone)]
pub struct NativeCallbackHandle {
    host_op_tx: HostOpSender,
    pending: NativeApplyPending,
    atom_table: Arc<AtomTable>,
    next_token: Arc<AtomicU64>,
}

impl NativeCallbackHandle {
    /// Build a handle from the scheduler's native-callback wiring. Called by
    /// `Scheduler::native_callback_handle`; not constructed directly by
    /// consumers.
    ///
    /// `next_token` is the scheduler-owned shared token counter: every handle a
    /// given scheduler hands out (the epmd consumer, an `erl_tracer`, the
    /// per-slot `sni_fun` handle) share one counter so their tokens never
    /// collide in the one shared [`NativeApplyPending`] map.
    pub fn new(
        host_op_tx: HostOpSender,
        pending: NativeApplyPending,
        atom_table: Arc<AtomTable>,
        next_token: Arc<AtomicU64>,
    ) -> Self {
        Self {
            host_op_tx,
            pending,
            atom_table,
            next_token,
        }
    }

    /// Convert callback arguments from ETF into the off-heap terms a
    /// [`HostOp`] carries.
    ///
    /// Each argument is converted and detached in one step: the intermediate
    /// scheduler-heap [`Term`](dreamvm_term::Term) is consumed by
    /// [`OffHeapTerm::detach`] immediately and never outlives the closure, so
    /// only the off-heap vector is built.
    fn detach_args(&self, args: &[EtfTerm]) -> Result<Vec<OffHeapTerm>, NativeCallbackError> {
        args.iter()
            .map(|a| {
                etf_to_dream_in_domain(a, &self.atom_table, self.host_op_tx.identity_domain(), None)
                    .map(|term| OffHeapTerm::detach(&term))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(NativeCallbackError::ArgConversion)
    }

    /// Queue `catch module:function(args)` on the VM and return the receiver the
    /// outcome will be sent down. Non-blocking; does no VM work itself.
    ///
    /// `args` are ETF terms (the `Send`-safe currency the native sites and the
    /// wire already speak); they are converted to VM terms here, next to the
    /// caller, as the native file host does for `request_apply` arguments.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallbackError::ArgConversion`] when an argument cannot
    /// become a DREAM term, or [`NativeCallbackError::SchedulerGone`] when the
    /// VM is no longer accepting callback work.
    ///
    /// # Panics
    ///
    /// Panics if the internal pending-registry mutex is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn request(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<oneshot::Receiver<EtfTerm>, NativeCallbackError> {
        let dream_args = self.detach_args(&args)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the sender before pushing the op: the drain pops it back out by
        // token (a one-shot sender cannot ride the `Clone + Eq` `HostOp` wire).
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, reply_tx);

        self.host_op_tx
            .send(HostOp::ApplyMfaNative {
                token,
                module,
                function,
                args: dream_args,
            })
            .map_err(|_| {
                // Scheduler gone: reclaim the deposited sender so it does not leak.
                self.pending
                    .lock()
                    .expect("native-apply registry poisoned")
                    .remove(&token);
                NativeCallbackError::SchedulerGone
            })?;

        Ok(reply_rx)
    }

    /// Apply `catch module:function(args)` on the VM and await the outcome.
    ///
    /// The `async` convenience over [`Self::request`]. Awaits off the scheduler
    /// thread on the caller's own task.
    ///
    /// # Errors
    ///
    /// Returns the dispatch errors from [`Self::request`], or
    /// [`NativeCallbackError::Cancelled`] if the VM stops before producing a
    /// result.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after dispatch leaves the native apply running to
    /// completion on the scheduler. Its result is discarded (the receiver is
    /// dropped); the registry entry is reclaimed when the scheduler sends the
    /// outcome or shuts down.
    pub async fn apply(
        &self,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<EtfTerm, NativeCallbackError> {
        let rx = self.request(module, function, args)?;
        rx.await.map_err(|_| NativeCallbackError::Cancelled)
    }

    /// Queue `catch Fun(args)` on the VM and return the receiver the outcome will
    /// be sent down. Non-blocking; does no VM work itself.
    ///
    /// The fun sibling of [`Self::request`]: the target is a closure value, not
    /// an `M:F`. This is the path the fun-valued consumers need (a TLS
    /// `sni_fun` / `verify_fun` is `fun((...)) -> ...`, not a module/function
    /// pair). `fun` and `args` are ETF terms (the `Send`-safe currency the native
    /// sites speak; a consumer holding a live DREAM closure encodes it with
    /// `dream_to_etf` first). They are converted to VM terms here; the fun
    /// decodes to a wire-decoded `NEW_FUN_EXT` closure that the drain resolves to
    /// its loaded lambda before entering it, the same fixup the interpreter's
    /// own `binary_to_term`-sourced `apply/2` uses.
    ///
    /// # Errors
    ///
    /// Returns [`NativeCallbackError::ArgConversion`] when the fun or an
    /// argument cannot become a DREAM term, or
    /// [`NativeCallbackError::SchedulerGone`] when the VM is no longer
    /// accepting callback work.
    ///
    /// # Panics
    ///
    /// Panics if the internal pending-registry mutex is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn request_fun(
        &self,
        fun: EtfTerm,
        args: Vec<EtfTerm>,
    ) -> Result<oneshot::Receiver<EtfTerm>, NativeCallbackError> {
        let dream_fun = etf_to_dream_in_domain(
            &fun,
            &self.atom_table,
            self.host_op_tx.identity_domain(),
            None,
        )
        .map_err(NativeCallbackError::ArgConversion)?;
        let dream_args = self.detach_args(&args)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the sender before pushing the op (see [`Self::request`]).
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, reply_tx);

        self.host_op_tx
            .send(HostOp::ApplyFunNative {
                token,
                fun: OffHeapTerm::detach(&dream_fun),
                args: dream_args,
            })
            .map_err(|_| {
                self.pending
                    .lock()
                    .expect("native-apply registry poisoned")
                    .remove(&token);
                NativeCallbackError::SchedulerGone
            })?;

        Ok(reply_rx)
    }

    /// Apply `catch Fun(args)` on the VM and await the outcome.
    ///
    /// The `async` convenience over [`Self::request_fun`]. Awaits off the
    /// scheduler thread on the caller's own task.
    ///
    /// # Errors
    ///
    /// Returns the dispatch errors from [`Self::request_fun`], or
    /// [`NativeCallbackError::Cancelled`] if the VM stops before producing a
    /// result.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after dispatch leaves the native apply running to
    /// completion on the scheduler. Its result is discarded (the receiver is
    /// dropped); the registry entry is reclaimed when the scheduler sends the
    /// outcome or shuts down.
    pub async fn apply_fun(
        &self,
        fun: EtfTerm,
        args: Vec<EtfTerm>,
    ) -> Result<EtfTerm, NativeCallbackError> {
        let rx = self.request_fun(fun, args)?;
        rx.await.map_err(|_| NativeCallbackError::Cancelled)
    }
}

thread_local! {
    /// The native-callback handle the scheduler driving the current slot
    /// installed, so an on-slot BIF can capture a handle without a layer edge to
    /// `dreamvm-sched`. `None` outside a slot (unit tests, off-slot BIF calls);
    /// a BIF that finds `None` treats the native-callback path as unavailable
    /// (for example, dynamic `sni_fun` reports that the callback path is
    /// unavailable).
    ///
    /// The scheduler installs a per-slot clone and clears it after the slot,
    /// preserving VM isolation when schedulers share a thread.
    static CURRENT_NATIVE_CALLBACK: RefCell<Option<NativeCallbackHandle>> =
        const { RefCell::new(None) };
}

/// Install `handle` as the native-callback handle for the running scheduler
/// slot. Paired with [`clear_current_native_callback_handle`] at slot end;
/// mirrors `async_bif::set_current_vm_state`.
pub fn set_current_native_callback_handle(handle: NativeCallbackHandle) {
    CURRENT_NATIVE_CALLBACK.with(|c| *c.borrow_mut() = Some(handle));
}

/// Remove the native-callback handle from the slot-scoped thread-local.
pub fn clear_current_native_callback_handle() {
    CURRENT_NATIVE_CALLBACK.with(|c| *c.borrow_mut() = None);
}

/// The native-callback handle for the scheduler slot currently active on this
/// thread, if any. An on-slot BIF (`ssl:listen/2`, `ssl:transport_accept/1`)
/// captures it to apply an Erlang fun/MFA on the VM off the scheduler.
pub fn current_native_callback_handle() -> Option<NativeCallbackHandle> {
    CURRENT_NATIVE_CALLBACK.with(|c| c.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle() -> NativeCallbackHandle {
        let (tx, _rx) = std::sync::mpsc::channel();
        NativeCallbackHandle::new(
            HostOpSender::without_wake_in_domain(tx, dreamvm_term::VmIdentityDomain::new()),
            Arc::new(std::sync::Mutex::new(HashMap::new())),
            Arc::new(AtomTable::default()),
            Arc::new(AtomicU64::new(0)),
        )
    }

    fn handle_with_receiver() -> (
        NativeCallbackHandle,
        std::sync::mpsc::Receiver<HostOp>,
        dreamvm_term::VmIdentityDomain,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let domain = dreamvm_term::VmIdentityDomain::new();
        (
            NativeCallbackHandle::new(
                HostOpSender::without_wake_in_domain(tx, domain.clone()),
                Arc::new(std::sync::Mutex::new(HashMap::new())),
                Arc::new(AtomTable::default()),
                Arc::new(AtomicU64::new(0)),
            ),
            rx,
            domain,
        )
    }

    #[test]
    fn thread_local_install_read_clear_round_trips() {
        // No handle installed on a fresh thread.
        assert!(current_native_callback_handle().is_none());

        set_current_native_callback_handle(handle());
        assert!(
            current_native_callback_handle().is_some(),
            "installed handle must be readable on the same thread"
        );

        clear_current_native_callback_handle();
        assert!(
            current_native_callback_handle().is_none(),
            "cleared slot must read back None"
        );
    }

    #[test]
    fn shared_token_counter_does_not_repeat_across_clones() {
        // Two clones of the same handle share the token counter (Arc), so a
        // request through each lands under a DISTINCT token in the one pending
        // map -- the invariant that lets the per-slot sni_fun handle coexist
        // with the epmd consumer's handle without clobbering senders.
        let h1 = handle();
        let h2 = h1.clone();
        let a = h1.next_token.fetch_add(1, Ordering::Relaxed);
        let b = h2.next_token.fetch_add(1, Ordering::Relaxed);
        assert_ne!(a, b, "clones must not hand out the same token");
    }

    #[test]
    fn mfa_request_classifies_nested_exact_current_and_stale_identities() {
        let (handle, rx, domain) = handle_with_receiver();
        let exact = erly_symbols::Pid::new(Atom::known("nonode@nohost"), 7, 0, 0);
        let stale = erly_symbols::Pid::new(Atom::known("nonode@nohost"), 8, 0, 1);

        let _reply = handle
            .request(
                Atom::known("erlang"),
                Atom::known("self"),
                vec![EtfTerm::Tuple(vec![
                    EtfTerm::Pid(exact),
                    EtfTerm::Pid(stale),
                ])],
            )
            .expect("callback request queues");

        let HostOp::ApplyMfaNative { args, .. } = rx.try_recv().expect("request queued") else {
            panic!("expected MFA callback request");
        };
        let dreamvm_term::ReprView::Tuple(elements) = args[0].as_term().view() else {
            panic!("expected nested tuple argument");
        };
        let dreamvm_term::ReprView::Pid(exact) = elements[0].view() else {
            panic!("expected exact pid");
        };
        let dreamvm_term::ReprView::Pid(stale) = elements[1].view() else {
            panic!("expected stale pid");
        };
        assert!(exact.local_parts(&domain).is_some());
        assert!(!stale.is_internal());
    }

    #[test]
    fn fun_request_classifies_nested_identity_in_the_fun_and_arguments() {
        let (handle, rx, domain) = handle_with_receiver();
        let exact_ref =
            erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[9]).expect("valid ref");
        let foreign_ref =
            erly_symbols::Ref::new(Atom::known("peer@host"), 2, &[10]).expect("valid ref");

        let _reply = handle
            .request_fun(
                EtfTerm::Tuple(vec![EtfTerm::Reference(exact_ref)]),
                vec![EtfTerm::Tuple(vec![EtfTerm::Reference(foreign_ref)])],
            )
            .expect("callback request queues");

        let HostOp::ApplyFunNative { fun, args, .. } = rx.try_recv().expect("request queued")
        else {
            panic!("expected fun callback request");
        };
        let dreamvm_term::ReprView::Tuple(fun_elements) = fun.as_term().view() else {
            panic!("expected tuple fun probe");
        };
        let dreamvm_term::ReprView::Ref(exact) = fun_elements[0].view() else {
            panic!("expected exact ref");
        };
        assert!(exact.local_parts(&domain).is_some());

        let dreamvm_term::ReprView::Tuple(arg_elements) = args[0].as_term().view() else {
            panic!("expected tuple argument probe");
        };
        let dreamvm_term::ReprView::Ref(foreign) = arg_elements[0].view() else {
            panic!("expected foreign ref");
        };
        assert!(!foreign.is_internal());
    }
}

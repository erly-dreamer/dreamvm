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
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_etf::{
    SelectedEtfTermBuildLimits, SelectedEtfTermBuildRecipe, SelectedEtfTermBuildRecipeFailure,
};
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
    /// A selected callback value could not become a bounded semantic recipe.
    #[cfg(feature = "term-heap-kernel-migration")]
    SelectedPreparation(SelectedEtfTermBuildRecipeFailure),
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
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::SelectedPreparation(e) => {
                write!(f, "native callback semantic preparation failed: {e}")
            }
            Self::SchedulerGone => write!(f, "native callback scheduler channel closed"),
            Self::Cancelled => write!(f, "native callback result channel closed before a value"),
        }
    }
}

impl std::error::Error for NativeCallbackError {}

/// Rootless callable identity for one selected native fun application.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug)]
pub enum SelectedNativeApplyFunTarget {
    /// The supplied ETF value is not callable and must complete as `undef`.
    Invalid,
    /// An external `fun M:F/A` callable.
    External {
        /// Defining module.
        module: Atom,
        /// Exported function.
        function: Atom,
        /// Arity encoded in the fun value.
        arity: u32,
    },
    /// A wire-decoded local fun whose lambda is resolved from current code.
    Local {
        /// Defining module.
        module: Atom,
        /// Callable arity, excluding the captured environment.
        arity: u32,
        /// Fun-table index within the defining module.
        index: u32,
        /// Digest of the defining module's fun body.
        new_uniq: [u8; 16],
        /// Ordered captured-value count at the end of the value recipe cohort.
        environment_len: usize,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyFunTarget {
    /// Defining module when this value is callable.
    #[must_use]
    pub fn module(&self) -> Option<&Atom> {
        match self {
            Self::Invalid => None,
            Self::External { module, .. } | Self::Local { module, .. } => Some(module),
        }
    }
}

/// Move-only selected native-fun source compiled before scheduler ingress.
///
/// The target carries only canonical scalar identity. `values` contains the
/// argument recipes followed by the local fun's captured environment, all in
/// invocation order. No ETF tree, execution word, or heap owner crosses the
/// host-operation channel.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a selected native fun source must enter the scheduler or be retired"]
pub struct SelectedNativeApplyFunSource {
    target: SelectedNativeApplyFunTarget,
    values: Vec<SelectedEtfTermBuildRecipe>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for SelectedNativeApplyFunSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectedNativeApplyFunSource")
            .field("target", &self.target)
            .field("value_count", &self.values.len())
            .finish()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyFunSource {
    const LIMITS: SelectedEtfTermBuildLimits =
        SelectedEtfTermBuildLimits::new(65_536, 32 * 1024 * 1024);

    fn recipe(
        value: &EtfTerm,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<SelectedEtfTermBuildRecipe, SelectedEtfTermBuildRecipeFailure> {
        SelectedEtfTermBuildRecipe::from_structurally_validated(
            value,
            identity_domain,
            Self::LIMITS,
        )
    }

    /// Compile one fun and argument cohort into scheduler-neutral recipes.
    ///
    /// # Errors
    ///
    /// Returns the recipe construction failure when the fun or an argument
    /// exceeds selected encoding limits or has invalid VM identity.
    pub fn from_etf(
        fun: &EtfTerm,
        args: &[EtfTerm],
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let (target, captures) = match fun {
            EtfTerm::Export(fun) => (
                SelectedNativeApplyFunTarget::External {
                    module: fun.module.clone(),
                    function: fun.function.clone(),
                    arity: u32::from(fun.arity),
                },
                &[][..],
            ),
            EtfTerm::NewFun(fun) => {
                identity_domain.classify_pid(fun.pid.clone(), None)?;
                (
                    SelectedNativeApplyFunTarget::Local {
                        module: fun.module.clone(),
                        arity: u32::from(fun.arity),
                        index: fun.index,
                        new_uniq: fun.uniq,
                        environment_len: fun.free_vars.len(),
                    },
                    fun.free_vars.as_slice(),
                )
            }
            _ => {
                let _validated = Self::recipe(fun, identity_domain)?;
                (SelectedNativeApplyFunTarget::Invalid, &[][..])
            }
        };
        let value_count = args
            .len()
            .checked_add(captures.len())
            .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(value_count)
            .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
        for value in args.iter().chain(captures) {
            values.push(Self::recipe(value, identity_domain)?);
        }
        Ok(Self { target, values })
    }

    /// Number of destination-neutral values retained by this source.
    #[must_use]
    pub fn value_count(&self) -> usize {
        self.values.len()
    }

    /// Consume this source into its rootless target and ordered recipes.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        SelectedNativeApplyFunTarget,
        Vec<SelectedEtfTermBuildRecipe>,
    ) {
        (self.target, self.values)
    }
}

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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let dream_fun = etf_to_dream_in_domain(
            &fun,
            &self.atom_table,
            self.host_op_tx.identity_domain(),
            None,
        )
        .map_err(NativeCallbackError::ArgConversion)?;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let dream_args = self.detach_args(&args)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let source =
            SelectedNativeApplyFunSource::from_etf(&fun, &args, self.host_op_tx.identity_domain())
                .map_err(NativeCallbackError::SelectedPreparation)?;

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();

        // Deposit the sender before pushing the op (see [`Self::request`]).
        self.pending
            .lock()
            .expect("native-apply registry poisoned")
            .insert(token, reply_tx);

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let operation = HostOp::ApplyFunNative {
            token,
            fun: OffHeapTerm::detach(&dream_fun),
            args: dream_args,
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let operation = HostOp::ApplyFunNative { token, source };

        self.host_op_tx.send(operation).map_err(|_| {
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_local_fun_source_retains_argument_then_capture_order() {
        let (handle, rx, _domain) = handle_with_receiver();
        let creator = erly_symbols::Pid::new(Atom::known("nonode@nohost"), 7, 0, 0);
        let fun = EtfTerm::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 1,
            uniq: [9; 16],
            index: 13,
            module: Atom::known("callback_fixture"),
            old_index: 2,
            old_uniq: 3,
            pid: creator,
            free_vars: vec![
                EtfTerm::Atom(Atom::known("capture_one")),
                EtfTerm::Atom(Atom::known("capture_two")),
            ],
        });

        let _reply = handle
            .request_fun(fun, vec![EtfTerm::Atom(Atom::known("argument"))])
            .expect("selected callback request queues");
        let HostOp::ApplyFunNative { source, .. } =
            rx.try_recv().expect("selected fun request queued")
        else {
            panic!("expected selected fun callback request");
        };
        let (target, values) = source.into_parts();
        let SelectedNativeApplyFunTarget::Local {
            module,
            arity,
            index,
            new_uniq,
            environment_len,
        } = target
        else {
            panic!("expected selected local fun target");
        };
        assert_eq!(module, Atom::known("callback_fixture"));
        assert_eq!(arity, 1);
        assert_eq!(index, 13);
        assert_eq!(new_uniq, [9; 16]);
        assert_eq!(environment_len, 2);
        let names = values
            .iter()
            .map(|recipe| {
                let mut names = Vec::new();
                recipe
                    .try_for_each_atom(|atom| {
                        names.push(atom.as_str().to_owned());
                        Ok::<_, core::convert::Infallible>(())
                    })
                    .unwrap();
                names
            })
            .collect::<Vec<_>>();
        assert_eq!(names, [["argument"], ["capture_one"], ["capture_two"]]);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_external_fun_source_retains_exact_mfa_and_arguments() {
        let (handle, rx, _domain) = handle_with_receiver();
        let fun = EtfTerm::Export(erly_etf::Export {
            module: Atom::known("erlang"),
            function: Atom::known("element"),
            arity: 2,
        });

        let _reply = handle
            .request_fun(
                fun,
                vec![
                    EtfTerm::SmallInteger(2),
                    EtfTerm::Atom(Atom::known("tuple")),
                ],
            )
            .expect("selected external callback request queues");
        let HostOp::ApplyFunNative { source, .. } =
            rx.try_recv().expect("selected fun request queued")
        else {
            panic!("expected selected fun callback request");
        };
        let (target, values) = source.into_parts();
        let SelectedNativeApplyFunTarget::External {
            module,
            function,
            arity,
        } = target
        else {
            panic!("expected selected external fun target");
        };
        assert_eq!(module, Atom::known("erlang"));
        assert_eq!(function, Atom::known("element"));
        assert_eq!(arity, 2);
        assert_eq!(values.len(), 2);
        let mut atoms = Vec::new();
        values[1]
            .try_for_each_atom(|atom| {
                atoms.push(atom.as_str().to_owned());
                Ok::<_, core::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(atoms, ["tuple"]);
    }
}

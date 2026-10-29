//! Native execution borrows the scheduler's original withdrawn resident.

use std::sync::{Arc, Mutex};

use dreamvm_native_code::{NativeCodeServiceFactory, NativeCodeServiceOwner, VmNativeTextPlan};

use crate::resident_store::RunLease;

/// Construct one native lifecycle owner and its paired execution consumer.
#[doc(hidden)]
pub trait SelectedNativeServiceBackendFactory: Send + Sync {
    /// Build a fresh service for this VM's finalized plan.
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction;
}

/// Reusable construction policy; each build creates independent VM state.
#[doc(hidden)]
#[derive(Clone)]
pub struct SelectedNativeServiceFactory(Arc<dyn SelectedNativeServiceBackendFactory>);

impl SelectedNativeServiceFactory {
    /// Retain a stateless construction policy.
    pub fn new(factory: impl SelectedNativeServiceBackendFactory + 'static) -> Self {
        Self(Arc::new(factory))
    }

    /// Construct a fresh pair after composition identity is finalized.
    pub fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        self.0.build(plan)
    }
}

struct LifecycleOnlyFactory(NativeCodeServiceFactory);

impl SelectedNativeServiceBackendFactory for LifecycleOnlyFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        self.0.build(plan).into()
    }
}

impl From<NativeCodeServiceFactory> for SelectedNativeServiceFactory {
    fn from(factory: NativeCodeServiceFactory) -> Self {
        Self::new(LifecycleOnlyFactory(factory))
    }
}

/// Move-only result of constructing a service and its weak execution provider.
///
/// The owner alone controls close and supplies the code-server grant. The
/// executor must not retain a second strong lifecycle owner.
#[doc(hidden)]
pub struct SelectedNativeServiceConstruction {
    owner: NativeCodeServiceOwner,
    executor: Option<Arc<dyn SelectedNativeExecutor>>,
}

impl SelectedNativeServiceConstruction {
    /// Pair the original lifecycle owner with its execution consumer.
    pub fn new(owner: NativeCodeServiceOwner, executor: Arc<dyn SelectedNativeExecutor>) -> Self {
        Self {
            owner,
            executor: Some(executor),
        }
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        NativeCodeServiceOwner,
        Option<Arc<dyn SelectedNativeExecutor>>,
    ) {
        (self.owner, self.executor)
    }
}

impl From<NativeCodeServiceOwner> for SelectedNativeServiceConstruction {
    fn from(owner: NativeCodeServiceOwner) -> Self {
        Self {
            owner,
            executor: None,
        }
    }
}

/// Scoped custody of the actual production execution lease.
///
/// Providers cannot construct a lease or recover a mutable Task, process, or
/// heap from this capsule. Every result returns this same capsule once.
#[doc(hidden)]
pub struct SelectedNativeRunLease<'store> {
    lease: RunLease<'store>,
    environment: Arc<crate::Environment>,
    term_lease: &'store dreamvm_term::SchedulerTermLease,
    identity_domain: &'store dreamvm_term::VmIdentityDomain,
    zero_charge_lexical_root_admissions: &'store mut usize,
}

impl<'store> SelectedNativeRunLease<'store> {
    pub(crate) fn new(
        lease: RunLease<'store>,
        environment: Arc<crate::Environment>,
        term_lease: &'store dreamvm_term::SchedulerTermLease,
        identity_domain: &'store dreamvm_term::VmIdentityDomain,
        zero_charge_lexical_root_admissions: &'store mut usize,
    ) -> Self {
        Self {
            lease,
            environment,
            term_lease,
            identity_domain,
            zero_charge_lexical_root_admissions,
        }
    }

    pub(crate) fn into_inner(self) -> RunLease<'store> {
        self.lease
    }

    /// Prepare a binding using this VM's original code server and BIF table.
    ///
    /// The code-server guard ends before an execution-state loan or native
    /// invocation. This does not grant entry into closing or purged code.
    pub fn with_native_binding<R>(
        &mut self,
        callback: impl FnOnce(
            &mut dreamvm_code_server::CodeServer,
            &Arc<dreamvm_bif_erlang::BifTable>,
        ) -> R,
    ) -> R {
        let mut server = self
            .environment
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        callback(&mut server, &self.environment.bifs.bif_table)
    }

    /// Lend the original stopped resident and services to a sealed term invocation.
    ///
    /// # Errors
    /// Refuses a non-BEAM resident, unavailable workspace or stale original entry.
    pub fn with_native_term_control_entry<'plan, R>(
        &mut self,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
        plan: &'plan dreamvm_interp::TermControlPlan,
        callback: impl for<'services, 'source, 'loan, 'term, 'dispatch, 'term_scope> FnOnce(
            &mut dreamvm_interp::NativeTermControlInvocationScope<
                'services,
                'source,
                'loan,
                'term,
                'dispatch,
                'term_scope,
                'plan,
            >,
        )
            -> R,
    ) -> Result<R, SelectedNativeLoanRefusal> {
        let environment = &self.environment;
        let term_lease = self.term_lease;
        let identity_domain = self.identity_domain;
        let zero_charge_lexical_root_admissions = &mut *self.zero_charge_lexical_root_admissions;
        self.lease
            .with_active_beam(|scope| {
                let (task, mut heap, _store, _resident) = scope.into_parts();
                task.try_prepare_lexical_semantic_workspace().map_err(|_| {
                    SelectedNativeLoanRefusal::Entry(
                        dreamvm_interp::NativeLocalCallEntryRefusal::Allocation,
                    )
                })?;
                let mut lexical_semantic_read_used = false;
                task.with_optional_lexical_semantic_workspace(|process, workspace, _home| {
                    SelectedNativeRunScope::new(
                        process,
                        &mut heap,
                        workspace,
                        &mut lexical_semantic_read_used,
                        zero_charge_lexical_root_admissions,
                        term_lease,
                        identity_domain,
                        environment.code_load_epoch.as_atomic(),
                    )
                    .with_native_term_control_entry(request, plan, callback)
                })
            })
            .map_err(|_| SelectedNativeLoanRefusal::NotBeam)?
    }
}

/// Borrow the original active quantum without restoring and reopening its lease.
/// Providers can borrow only the existing typed interpreter entry loan.
#[doc(hidden)]
pub struct SelectedNativeRunScope<'scope, 'heap, 'dispatch, 'ctx> {
    source: SelectedNativeRunScopeSource<'scope, 'heap, 'dispatch, 'ctx>,
    parked_native_callers: Option<&'scope mut Vec<NativeExternalCallerControl>>,
    epoch: &'scope std::sync::atomic::AtomicU64,
    trace_generation: Option<&'scope std::sync::atomic::AtomicU64>,
    quiet_refill: Option<&'scope mut NativeQuietRefill<'scope>>,
}

pub(crate) type NativeQuietRefill<'scope> = dyn for<'ctx> FnMut(
        &mut dreamvm_interp::ProcessImpl,
        &mut dreamvm_interp::ProcessBifCtx<'ctx, '_>,
        dreamvm_gc::ProcessHeapObservation,
        usize,
        i32,
    ) -> Option<i32>
    + 'scope;
enum SelectedNativeRunScopeSource<'scope, 'heap, 'dispatch, 'ctx> {
    Direct {
        process: &'scope mut dreamvm_interp::ProcessImpl,
        heap: &'scope mut dreamvm_gc::ProcessTermScope<'heap>,
        workspace: Option<&'scope mut dreamvm_term::PreparedLexicalSemanticWorkspace>,
        read_used_this_lease: &'scope mut bool,
        zero_charge_lexical_root_admissions: &'scope mut usize,
        term_lease: &'scope dreamvm_term::SchedulerTermLease,
        identity_domain: &'scope dreamvm_term::VmIdentityDomain,
    },
    Dispatcher {
        dispatcher: &'scope mut dreamvm_interp::Dispatcher<'dispatch, 'ctx, 'heap>,
        // Borrowed from Environment for this RunLease. Entry joins it to the
        // fully validated current key before it can skip later key rechecks.
        identity_runtime_owner: Option<&'scope dreamvm_term::VmIdentityRuntimeOwner>,
    },
}

impl<'scope, 'heap, 'dispatch, 'ctx> SelectedNativeRunScope<'scope, 'heap, 'dispatch, 'ctx> {
    /// Read the actual process bank after a scoped entry refuses its loan.
    #[doc(hidden)]
    pub fn frozen_native_integer_bank_pending(&self) -> bool {
        match &self.source {
            SelectedNativeRunScopeSource::Direct { process, .. } => {
                process.frozen_native_integer_bank_pending()
            }
            SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } => {
                dispatcher.frozen_native_integer_bank_pending()
            }
        }
    }

    /// Advance this test's original epoch at a successful candidate frontier.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_advance_native_code_epoch(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// Observe the original Task's parked controls after caller preparation.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn parked_external_caller_count(&self) -> Option<usize> {
        self.parked_native_callers
            .as_ref()
            .map(|callers| callers.iter().filter(|control| control.is_live()).count())
    }

    /// Include marked Boxes until their original post-lease retirement drain.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn parked_external_caller_storage_count(&self) -> Option<usize> {
        self.parked_native_callers
            .as_ref()
            .map(|callers| callers.len())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "borrow the original runtime services and quantum read allowance"
    )]
    pub(crate) fn new(
        process: &'scope mut dreamvm_interp::ProcessImpl,
        heap: &'scope mut dreamvm_gc::ProcessTermScope<'heap>,
        workspace: Option<&'scope mut dreamvm_term::PreparedLexicalSemanticWorkspace>,
        read_used_this_lease: &'scope mut bool,
        zero_charge_lexical_root_admissions: &'scope mut usize,
        term_lease: &'scope dreamvm_term::SchedulerTermLease,
        identity_domain: &'scope dreamvm_term::VmIdentityDomain,
        epoch: &'scope std::sync::atomic::AtomicU64,
    ) -> Self {
        Self {
            source: SelectedNativeRunScopeSource::Direct {
                process,
                heap,
                workspace,
                read_used_this_lease,
                zero_charge_lexical_root_admissions,
                term_lease,
                identity_domain,
            },
            epoch,
            parked_native_callers: None,
            trace_generation: None,
            quiet_refill: None,
        }
    }

    /// Bind the original dispatcher and optional RunLease identity proof.
    /// `None` retains full current-key validation on every context operation.
    pub(crate) fn with_dispatcher(
        dispatcher: &'scope mut dreamvm_interp::Dispatcher<'dispatch, 'ctx, 'heap>,
        epoch: &'scope std::sync::atomic::AtomicU64,
        identity_runtime_owner: Option<&'scope dreamvm_term::VmIdentityRuntimeOwner>,
        parked_native_callers: &'scope mut Vec<NativeExternalCallerControl>,
    ) -> Self {
        Self {
            source: SelectedNativeRunScopeSource::Dispatcher {
                dispatcher,
                identity_runtime_owner,
            },
            epoch,
            parked_native_callers: Some(parked_native_callers),
            trace_generation: None,
            quiet_refill: None,
        }
    }

    /// Retain the original selected trace-generation source for the lifetime
    /// of this synchronous execution scope.
    pub(crate) fn with_trace_generation(
        mut self,
        trace_generation: &'scope std::sync::atomic::AtomicU64,
    ) -> Self {
        self.trace_generation = Some(trace_generation);
        self
    }

    /// Borrow the original slot's quiet budget turn, without retaining its
    /// process, BIF context, or scalar stack receipt past one call.
    pub(crate) fn with_quiet_refill(
        mut self,
        refill: &'scope mut NativeQuietRefill<'scope>,
    ) -> Self {
        self.quiet_refill = Some(refill);
        self
    }

    /// Borrow the selected entry's original code server and BIF table.
    ///
    /// Dispatcher-backed entry uses its live slot context. A direct lease has
    /// no slot dispatcher and therefore declines this cold-entry operation.
    #[doc(hidden)]
    pub fn with_native_binding<R>(
        &mut self,
        callback: impl FnOnce(&mut dreamvm_code_server::CodeServer, &dreamvm_bif_erlang::BifTable) -> R,
    ) -> Option<R> {
        match &mut self.source {
            SelectedNativeRunScopeSource::Direct { .. } => None,
            SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } => {
                dispatcher.with_native_binding(callback)
            }
        }
    }

    /// Borrow the exact restored callable and its original binding services.
    #[cfg(feature = "scoped-transaction-jit")]
    pub fn with_native_transaction_binding<R>(
        &mut self,
        request: &dreamvm_interp::NativeTransactionEntryRequest,
        callback: impl FnOnce(
            &dreamvm_code_server::CallableGenerationLease,
            &mut dreamvm_code_server::CodeServer,
            &dreamvm_bif_erlang::BifTable,
        ) -> R,
    ) -> Option<R> {
        match &mut self.source {
            SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } => {
                dispatcher.with_native_transaction_binding(request, callback)
            }
            SelectedNativeRunScopeSource::Direct { .. } => None,
        }
    }

    /// Observe the original code epoch for a cold scalar projection.
    #[doc(hidden)]
    pub fn observed_code_epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Consume the matching original parked caller before rebinding a return.
    #[doc(hidden)]
    pub fn take_returned_caller(
        &mut self,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
    ) -> Option<Box<dyn SelectedNativeContinuation>> {
        let callers = self.parked_native_callers.as_deref_mut()?;
        let index = callers
            .iter()
            .rposition(|control| control.matches(request))?;
        callers.remove(index).take()
    }

    /// Preadmit one external caller while the original Dispatcher stays live.
    #[doc(hidden)]
    pub fn prepare_external_caller(
        &mut self,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
    ) -> Result<PreparedNativeExternalCaller, SelectedNativeLoanRefusal> {
        let callers = self
            .parked_native_callers
            .as_deref_mut()
            .ok_or(SelectedNativeLoanRefusal::NotBeam)?;
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &mut self.source else {
            return Err(SelectedNativeLoanRefusal::NotBeam);
        };
        prepare_external_caller(callers, 1, |retirement| {
            dispatcher.prepare_external_caller_storage(request, retirement)
        })
    }
    /// Prepare one exact future packet source before the machine loan.
    #[doc(hidden)]
    pub fn prepare_native_machine_child(
        &self,
        caller: &dreamvm_interp::NativeLocalCallEntryRequest,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        source: dreamvm_ir::InstructionSource,
    ) -> Option<(
        dreamvm_interp::NativeLocalCallEntryRequest,
        dreamvm_interp::NativeMachineChildSite,
    )> {
        self.parked_native_callers.as_ref()?;
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &self.source else {
            return None;
        };
        dispatcher.prepare_native_machine_child(caller, packet, source)
    }

    /// Preadmit one Task control seat and both original bank extents.
    #[doc(hidden)]
    pub fn admit_native_machine_child(
        &mut self,
        site: &mut dreamvm_interp::NativeMachineChildSite,
        parent_capacity: usize,
        child_capacity: usize,
    ) -> Result<(), SelectedNativeLoanRefusal> {
        let callers = self
            .parked_native_callers
            .as_deref_mut()
            .ok_or(SelectedNativeLoanRefusal::NotBeam)?;
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &mut self.source else {
            return Err(SelectedNativeLoanRefusal::NotBeam);
        };
        callers.try_reserve(1).map_err(|_| {
            SelectedNativeLoanRefusal::Entry(
                dreamvm_interp::NativeLocalCallEntryRefusal::Allocation,
            )
        })?;
        dispatcher
            .admit_native_machine_child(site, parent_capacity, child_capacity)
            .map_err(SelectedNativeLoanRefusal::Entry)
    }

    /// Commit an actual entered child after every machine and bank loan ends.
    #[doc(hidden)]
    pub fn commit_entered_native_machine_child(
        &mut self,
        caller: &dreamvm_interp::NativeLocalCallEntryRequest,
        child: &dreamvm_interp::NativeLocalCallEntryRequest,
        site: dreamvm_interp::NativeMachineChildSite,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        stopped: dreamvm_interp::NativeIntegerBankResume,
        status: u32,
    ) -> Result<(), SelectedNativeLoanRefusal> {
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &mut self.source else {
            return Err(SelectedNativeLoanRefusal::NotBeam);
        };
        dispatcher
            .commit_entered_native_machine_child(caller, child, site, packet, stopped, status)
            .map_err(SelectedNativeLoanRefusal::Entry)
    }

    /// Qualify a ready callee against the original Dispatcher call source.
    #[doc(hidden)]
    pub fn prepare_ready_native_external_call(
        &self,
        caller: &dreamvm_interp::NativeLocalCallEntryRequest,
        retirement_pending: bool,
    ) -> Option<(
        dreamvm_interp::NativeLocalCallEntryRequest,
        dreamvm_interp::NativeReadyExternalCall,
    )> {
        // The exclusive machine/read loan cannot retire an attachment.
        // Reuse its original snapshot rather than locking every parked control
        // again after that loan has ended.
        if retirement_pending {
            return None;
        }
        self.parked_native_callers.as_ref()?;
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &self.source else {
            return None;
        };
        dispatcher.prepare_ready_native_external_call(caller)
    }

    /// Reserve the next bank and original parked-control seats before effects.
    ///
    /// # Errors
    /// Refuses an absent original Dispatcher, stale pending source or storage
    /// reservation failure before committing the user call.
    #[doc(hidden)]
    pub fn admit_ready_native_external_call(
        &mut self,
        permit: &mut dreamvm_interp::NativeReadyExternalCall,
        capacity: usize,
        has_external_calls: bool,
    ) -> Result<Option<PreparedNativeExternalCaller>, SelectedNativeLoanRefusal> {
        let callers = self
            .parked_native_callers
            .as_deref_mut()
            .ok_or(SelectedNativeLoanRefusal::NotBeam)?;
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &mut self.source else {
            return Err(SelectedNativeLoanRefusal::NotBeam);
        };
        if has_external_calls {
            // One seat parks the old caller now; the other belongs to the
            // prepared callee's next external boundary.
            prepare_external_caller(callers, 2, |retirement| {
                dispatcher.admit_ready_native_external_call(permit, capacity, Some(retirement))
            })
            .map(Some)
        } else {
            callers.try_reserve(1).map_err(|_| {
                SelectedNativeLoanRefusal::Entry(
                    dreamvm_interp::NativeLocalCallEntryRefusal::Allocation,
                )
            })?;
            dispatcher
                .admit_ready_native_external_call(permit, capacity, None)
                .map_err(SelectedNativeLoanRefusal::Entry)?;
            Ok(None)
        }
    }

    /// Commit only after all candidate owners exist. A false result retains
    /// the original unpaid caller source for ordinary dispatch.
    ///
    /// # Panics
    /// Panics if a fully qualified original call fails its observer-free commit.
    #[doc(hidden)]
    pub fn commit_ready_native_external_call(
        &mut self,
        caller: &dreamvm_interp::NativeLocalCallEntryRequest,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
        permit: dreamvm_interp::NativeReadyExternalCall,
    ) -> bool {
        let SelectedNativeRunScopeSource::Dispatcher { dispatcher, .. } = &mut self.source else {
            return false;
        };
        dispatcher.commit_ready_native_external_call(caller, request, permit)
    }

    /// Move the successful ready transfer's old control to its original Task.
    /// This operation consumes a seat admitted before the call commit.
    ///
    /// # Panics
    /// Panics if the original Task or admitted seat disappears between the
    /// prepared call and its successful commit.
    #[doc(hidden)]
    pub fn park_ready_native_caller(&mut self, control: NativeExternalCallerControl) {
        let callers = self
            .parked_native_callers
            .as_deref_mut()
            .expect("original Task callers");
        assert!(
            callers.len() < callers.capacity(),
            "ready transfer preadmits its parked seat"
        );
        callers.push(control);
    }

    /// Lend the sealed term invocation with this quantum's original services.
    ///
    /// # Errors
    /// Refuses absent workspace or stale original source before invoking the callback.
    pub fn with_native_term_control_entry<'plan, R>(
        &mut self,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
        plan: &'plan dreamvm_interp::TermControlPlan,
        callback: impl for<'services, 'source, 'loan, 'term, 'native_dispatch, 'term_scope> FnOnce(
            &mut dreamvm_interp::NativeTermControlInvocationScope<
                'services,
                'source,
                'loan,
                'term,
                'native_dispatch,
                'term_scope,
                'plan,
            >,
        )
            -> R,
    ) -> Result<R, SelectedNativeLoanRefusal> {
        let epoch = self.epoch;
        match &mut self.source {
            SelectedNativeRunScopeSource::Direct {
                process,
                heap,
                workspace,
                read_used_this_lease,
                zero_charge_lexical_root_admissions,
                term_lease,
                identity_domain,
            } => {
                let workspace = workspace
                    .as_deref_mut()
                    .ok_or(SelectedNativeLoanRefusal::Entry(
                        dreamvm_interp::NativeLocalCallEntryRefusal::Stale,
                    ))?;
                process
                    .with_native_local_call_entry(request, heap, |mut original| {
                        original.with_term_control_plan(plan, |mut sealed| {
                            let mut invocation =
                                dreamvm_interp::NativeTermControlInvocationScope::new(
                                    &mut sealed,
                                    workspace,
                                    read_used_this_lease,
                                    zero_charge_lexical_root_admissions,
                                    term_lease,
                                    identity_domain,
                                    epoch,
                                )?;
                            Ok(callback(&mut invocation))
                        })?
                    })
                    .map_err(SelectedNativeLoanRefusal::Entry)?
                    .map_err(SelectedNativeLoanRefusal::Entry)
            }
            SelectedNativeRunScopeSource::Dispatcher {
                dispatcher,
                identity_runtime_owner,
            } => dispatcher
                .with_native_local_call_context(request, *identity_runtime_owner, |mut original| {
                    original.with_term_control_plan(plan, |mut sealed| {
                        let mut invocation =
                            dreamvm_interp::NativeTermControlInvocationScope::new_with_process_bif_context(
                                &mut sealed,
                                epoch,
                            )?;
                        Ok(callback(&mut invocation))
                    })?
                })
                .map_err(SelectedNativeLoanRefusal::Entry)?
                .map_err(SelectedNativeLoanRefusal::Entry),
        }
    }

    /// Lend the current Dispatcher to a fresh, source-qualified transaction.
    ///
    /// # Errors
    /// Refuses a moved offer, non-Dispatcher source or stale original state.
    #[cfg(feature = "scoped-transaction-jit")]
    #[allow(
        clippy::too_many_arguments,
        reason = "the lexical lender borrows each existing owner and proof without a new aggregate"
    )]
    pub fn with_native_transaction_entry<'plan, R>(
        &mut self,
        request: &dreamvm_interp::NativeTransactionEntryRequest,
        plan: &'plan dreamvm_native_statepoint::TransactionPlan,
        operations: &'plan [Option<dreamvm_interp::NativeTransactionOperation>],
        scalars: &'plan [Option<dreamvm_native_statepoint::TransactionScalarInterval>],
        return_path: Option<&'plan dreamvm_native_statepoint::TransactionReturnPath>,
        return_kinds: Option<&'plan [Option<dreamvm_native_statepoint::TransactionSiteKind>]>,
        observed_epoch: u64,
        callback: impl for<'lend> FnOnce(
            dreamvm_interp::NativeTransactionInvocationScope<'lend, 'dispatch, 'ctx, 'heap, 'plan>,
        ) -> R,
    ) -> Result<R, SelectedNativeLoanRefusal> {
        let source = request.source().ok_or(SelectedNativeLoanRefusal::Entry(
            dreamvm_interp::NativeLocalCallEntryRefusal::Stale,
        ))?;
        let ordinal = plan
            .ordinal(source)
            .ok_or(SelectedNativeLoanRefusal::Entry(
                dreamvm_interp::NativeLocalCallEntryRefusal::Stale,
            ))?;
        match &mut self.source {
            SelectedNativeRunScopeSource::Dispatcher {
                dispatcher,
                identity_runtime_owner,
            } => {
                let invocation = dreamvm_interp::NativeTransactionInvocationScope::new(
                    dispatcher,
                    request,
                    plan,
                    operations,
                    scalars,
                    return_path,
                    return_kinds,
                    *identity_runtime_owner,
                    self.epoch,
                    observed_epoch,
                    ordinal,
                )
                .map_err(SelectedNativeLoanRefusal::Entry)?;
                Ok(callback(invocation))
            }
            SelectedNativeRunScopeSource::Direct { .. } => Err(SelectedNativeLoanRefusal::Entry(
                dreamvm_interp::NativeLocalCallEntryRefusal::Stale,
            )),
        }
    }

    /// Lend the current Dispatcher to a source-qualified canonical run.
    ///
    /// # Errors
    /// Refuses an absent Dispatcher or a stale source and generation.
    #[cfg(feature = "canonical-run-jit")]
    pub fn with_native_canonical_run_entry<R>(
        &mut self,
        plan: &dreamvm_native_statepoint::TransactionPlan,
        ordinal: u32,
        observed_epoch: u64,
        callback: impl for<'lend> FnOnce(
            dreamvm_interp::NativeCanonicalRunScope<'lend, 'dispatch, 'ctx, 'heap>,
        ) -> R,
    ) -> Result<R, SelectedNativeLoanRefusal> {
        match &mut self.source {
            SelectedNativeRunScopeSource::Dispatcher {
                dispatcher,
                identity_runtime_owner,
            } => {
                let invocation = dreamvm_interp::NativeCanonicalRunScope::new(
                    dispatcher,
                    plan,
                    ordinal,
                    *identity_runtime_owner,
                    self.epoch,
                    observed_epoch,
                )
                .map_err(SelectedNativeLoanRefusal::Entry)?;
                Ok(callback(invocation))
            }
            SelectedNativeRunScopeSource::Direct { .. } => Err(SelectedNativeLoanRefusal::Entry(
                dreamvm_interp::NativeLocalCallEntryRefusal::Stale,
            )),
        }
    }

    /// Lend the original accepted invocation in this already active quantum.
    /// The callback receives the same pre-loan pending-retirement snapshot used
    /// by quiet polling, so its result can retain that scalar for ready entry.
    ///
    /// # Errors
    /// Returns the original interpreter's exact entry refusal.
    pub fn with_native_local_call_entry<R>(
        &mut self,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
        callback: impl for<'loan, 'term> FnOnce(
            dreamvm_interp::NativeLocalCallLoan<'loan, 'term>,
            &mut dyn FnMut(
                &mut dreamvm_interp::NativeLocalCallLoan<'loan, 'term>,
                u64,
                usize,
                i32,
            ) -> Option<i32>,
            bool,
        ) -> R,
    ) -> Result<R, SelectedNativeLoanRefusal> {
        let epoch = self.epoch;
        let mut refill = self.quiet_refill.as_deref_mut();
        // No attachment can retire inside the exclusive machine/read loan.
        // A marked original owner must reach the existing restored slot drain
        // rather than accumulating across indefinitely repeated quiet refills.
        let retirement_pending = self.parked_native_callers.as_ref().is_some_and(|callers| {
            callers
                .iter()
                .any(NativeExternalCallerControl::retirement_pending)
        });
        match &mut self.source {
            SelectedNativeRunScopeSource::Direct { process, heap, .. } => process
                .with_native_local_call_entry(request, heap, |loan| {
                    callback(loan, &mut |_, _, _, _| None, retirement_pending)
                })
                .map_err(SelectedNativeLoanRefusal::Entry),
            SelectedNativeRunScopeSource::Dispatcher {
                dispatcher,
                identity_runtime_owner,
            } => dispatcher
                .with_native_local_call_entry(request, *identity_runtime_owner, |loan, context| {
                    let mut poll = |loan: &mut dreamvm_interp::NativeLocalCallLoan<'_, '_>,
                                    observed_epoch,
                                    stack_words,
                                    remaining| {
                        if retirement_pending
                            || epoch.load(std::sync::atomic::Ordering::Acquire) != observed_epoch
                        {
                            return None;
                        }
                        let refill = refill.as_deref_mut()?;
                        loan.with_native_quiet_budget(|process, heap| {
                            refill(process, context, heap, stack_words, remaining)
                        })
                    };
                    callback(loan, &mut poll, retirement_pending)
                })
                .map_err(SelectedNativeLoanRefusal::Entry),
        }
    }
}

/// Published native outcome with rootless control retirement deferred until
/// the scheduler restores its original active borrower.
#[doc(hidden)]
pub struct SelectedNativeScopedRunResult {
    outcome: SelectedNativeOutcome,
    retirement: Option<Box<dyn SelectedNativeContinuation>>,
}
impl SelectedNativeScopedRunResult {
    /// Preserve nonretained original control until owner restoration.
    pub fn new(
        outcome: SelectedNativeOutcome,
        retirement: Option<Box<dyn SelectedNativeContinuation>>,
    ) -> Self {
        Self {
            outcome,
            retirement,
        }
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        SelectedNativeOutcome,
        Option<Box<dyn SelectedNativeContinuation>>,
    ) {
        (self.outcome, self.retirement)
    }
}

/// A refusal preserves the original execution owner and bytecode state.
#[doc(hidden)]
pub enum SelectedNativeLoanRefusal {
    /// The lease does not contain an active BEAM execution.
    NotBeam,
    /// Original interpreter state refuses this entry loan.
    Entry(dreamvm_interp::NativeLocalCallEntryRefusal),
}

/// Native provider bound to one original VM service.
#[doc(hidden)]
pub trait SelectedNativeExecutor: dreamvm_interp::NativeLocalCallEntryProbe {
    /// Whether the original installed service currently admits its execution tier.
    /// This observation grants no entry, binding or lifecycle authority.
    fn execution_available(&self) -> bool;

    /// Consume a committed local call boundary and return its lease once.
    fn enter<'store>(
        &self,
        lease: SelectedNativeRunLease<'store>,
        request: dreamvm_interp::NativeLocalCallEntryRequest,
    ) -> SelectedNativeRunResult<'store>;

    /// Try a cold term entry inside the original dispatcher's live slot.
    ///
    /// `None` declines without consuming interpreter state; the dispatcher
    /// continues ordinary bytecode with its current owner. A result means the
    /// entry ran and its outcome must cross the scheduler's native settlement
    /// boundary.
    fn enter_in_scope(
        &self,
        _scope: SelectedNativeRunScope<'_, '_, '_, '_>,
        _request: dreamvm_interp::NativeLocalCallEntryRequest,
    ) -> Option<SelectedNativeScopedRunResult> {
        None
    }

    /// Try a fresh transaction offer in its original Dispatcher slot.
    #[cfg(feature = "scoped-transaction-jit")]
    fn enter_transaction_in_scope(
        &self,
        _scope: SelectedNativeRunScope<'_, '_, '_, '_>,
        _request: &dreamvm_interp::NativeTransactionEntryRequest,
    ) -> Option<SelectedNativeScopedRunResult> {
        None
    }
}

/// Preadmitted custody for one generated caller, with no retained term banks.
#[doc(hidden)]
pub struct PreparedNativeExternalCaller(NativeExternalCallerControl);
fn prepare_external_caller(
    callers: &mut Vec<NativeExternalCallerControl>,
    additional_callers: usize,
    store: impl FnOnce(
        Box<dyn dreamvm_interp::NativeExternalCallerRetirement>,
    ) -> Result<(), dreamvm_interp::NativeLocalCallEntryRefusal>,
) -> Result<PreparedNativeExternalCaller, SelectedNativeLoanRefusal> {
    callers.retain(NativeExternalCallerControl::has_control);
    let allocation_refusal = || {
        SelectedNativeLoanRefusal::Entry(dreamvm_interp::NativeLocalCallEntryRefusal::Allocation)
    };
    callers
        .try_reserve(additional_callers)
        .map_err(|_| allocation_refusal())?;
    let control = NativeExternalCallerControl(
        triomphe::Arc::try_new(Mutex::new(NativeExternalCallerControlState::default()))
            .map_err(|_| allocation_refusal())?,
    );
    let mut exact = Vec::new();
    exact
        .try_reserve_exact(1)
        .map_err(|_| allocation_refusal())?;
    if exact.capacity() != 1 {
        return Err(allocation_refusal());
    }
    exact.push(ExternalCallerRetirement {
        control: control.clone(),
        returned: false,
    });
    let retirement: Box<[ExternalCallerRetirement; 1]> = exact
        .into_boxed_slice()
        .try_into()
        .map_err(|_| allocation_refusal())?;
    store(retirement).map_err(SelectedNativeLoanRefusal::Entry)?;
    Ok(PreparedNativeExternalCaller(control))
}
impl PreparedNativeExternalCaller {
    /// Install the original move-only control without another allocation.
    pub fn park(
        self,
        continuation: Box<dyn SelectedNativeContinuation>,
    ) -> NativeExternalCallerControl {
        self.0
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .continuation = Some(continuation);
        self.0
    }
}
/// Shared retirement of one original control, never an execution capability.
#[doc(hidden)]
#[derive(Clone)]
pub struct NativeExternalCallerControl(triomphe::Arc<Mutex<NativeExternalCallerControlState>>);
#[derive(Default)]
struct NativeExternalCallerControlState {
    continuation: Option<Box<dyn SelectedNativeContinuation>>,
    retired: bool,
}
impl NativeExternalCallerControl {
    fn retirement_pending(&self) -> bool {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.retired && state.continuation.is_some()
    }
    fn has_control(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .continuation
            .is_some()
    }
    #[cfg(feature = "test-observability")]
    pub(crate) fn is_live(&self) -> bool {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.retired && state.continuation.is_some()
    }
    pub(crate) fn matches(&self, request: &dreamvm_interp::NativeLocalCallEntryRequest) -> bool {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.retired
            && state
                .continuation
                .as_ref()
                .is_some_and(|control| control.invocation().same_invocation(request))
    }
    pub(crate) fn take(&self) -> Option<Box<dyn SelectedNativeContinuation>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .continuation
            .take()
    }
    pub(crate) fn take_retired(&self) -> Option<Box<dyn SelectedNativeContinuation>> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.retired {
            state.continuation.take()
        } else {
            None
        }
    }
    fn retire(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retired = true;
    }
    pub(crate) fn frozen_parent_frames_at(
        &self,
        process: &dreamvm_interp::ProcessImpl,
        index: Option<usize>,
        limit: usize,
    ) -> Option<(Vec<String>, usize)> {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let control = state.continuation.as_ref()?;
        process
            .retained_native_caller_matches(index, control.invocation())
            .then(|| control.frozen_parent_frames(process, limit))
            .flatten()
    }
    pub(crate) fn materialize_retained_for_frame_observer(
        &self,
        process: &mut dreamvm_interp::ProcessImpl,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) {
        // Materialization can consume this control's original attachment.
        // End its mutex guard before that attachment can mark retirement.
        let Some(continuation) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .continuation
            .take()
        else {
            return;
        };
        let published = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            continuation.materialize_retained_for_frame_observer(process, heap)
        }));
        {
            let mut state = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.retired |= match &published {
                Ok(published) => *published,
                Err(_) => true,
            };
            state.continuation = Some(continuation);
        }
        if let Err(incident) = published {
            std::panic::resume_unwind(incident);
        }
    }
}
struct ExternalCallerRetirement {
    control: NativeExternalCallerControl,
    returned: bool,
}
impl dreamvm_interp::NativeExternalCallerRetirement for ExternalCallerRetirement {
    fn returned(&mut self) {
        self.returned = true;
    }
}
impl Drop for ExternalCallerRetirement {
    fn drop(&mut self) {
        if !self.returned {
            self.control.retire();
        }
    }
}

/// Suspended native control. The interpreter inventory owns any retained
/// process bank roots, while this control retains the original code binding.
#[doc(hidden)]
pub trait SelectedNativeContinuation: Send + Sync {
    /// Borrow its original invocation solely for an exact restored-frame join.
    fn invocation(&self) -> &dreamvm_interp::NativeLocalCallEntryRequest;
    /// Whether resume needs the original slot Dispatcher and shared term context.
    /// Integer and term continuations use that Dispatcher for native reentry.
    fn requires_process_term_context(&self) -> bool {
        false
    }
    /// Materialize a frozen frame only when a frame observer needs ordinary
    /// X/Y and return records. Other selected products have canonical frames.
    fn materialize_for_frame_observer(
        &self,
        _process: &mut dreamvm_interp::ProcessImpl,
        _heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) {
    }
    /// Transfer a frame-attached bank through this control's original packet.
    /// Return true when this executable owner must retire after the lease ends.
    fn materialize_retained_for_frame_observer(
        &self,
        _process: &mut dreamvm_interp::ProcessImpl,
        _heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> bool {
        false
    }
    /// Render only frozen native parent returns for the stopped wedge snapshot.
    /// The original binding qualifies the coordinates without publishing roots.
    fn frozen_parent_frames(
        &self,
        _process: &dreamvm_interp::ProcessImpl,
        _limit: usize,
    ) -> Option<(Vec<String>, usize)> {
        None
    }
    /// Resume retained control within the scheduler's original active quantum.
    /// All original interpreter publication completes before the outcome returns.
    fn resume_in_scope(
        self: Box<Self>,
        scope: SelectedNativeRunScope<'_, '_, '_, '_>,
    ) -> SelectedNativeScopedRunResult;
    /// Resume using a fresh lease of the same resident.
    fn resume<'store>(
        self: Box<Self>,
        lease: SelectedNativeRunLease<'store>,
    ) -> SelectedNativeRunResult<'store>;
}

/// Once-only return of the original lease after native entry or resume.
#[doc(hidden)]
pub struct SelectedNativeRunResult<'store> {
    lease: SelectedNativeRunLease<'store>,
    outcome: SelectedNativeOutcome,
}

/// Control outcome after original interpreter state is published.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "forward original move-only pending requests without post-effect allocation"
)]
pub enum SelectedNativeOutcome {
    /// Resume ordinary bytecode at the original installed continuation.
    ContinueBytecode,
    /// Forward the original term-operation request to ordinary Task settlement.
    Pending(dreamvm_interp::InterpError),
    /// A scoped transaction retains its canonical interpreter and Task owners.
    #[cfg(feature = "scoped-transaction-jit")]
    Transaction(SelectedNativeTransactionOutcome),
    /// Exact caught framework incident retires only after owner restoration.
    FrameworkPanic {
        payload: Box<dyn core::any::Any + Send>,
        displaced: Option<dreamvm_interp::NativeTermControlResult>,
    },
    /// Consume the exact paid Return without copying the original result bank.
    Return(dreamvm_interp::NativeTermReturnRequest),
    /// Execute original external dispatch with inert caller control on its frame.
    ParkExternal(NativeExternalCallerControl),
    /// Yield after publishing the complete current and parent roots.
    Yield(Box<dyn SelectedNativeContinuation>),
    /// Generated execution violates its independently checked packet contract.
    ProtocolFailure {
        displaced: Option<dreamvm_interp::NativeTermControlResult>,
    },
}

/// Outcome of a transaction with no retained native continuation.
#[cfg(feature = "scoped-transaction-jit")]
#[doc(hidden)]
pub enum SelectedNativeTransactionOutcome {
    /// Continue at the canonical bytecode source.
    ContinueBytecode,
    /// Normal termination remains rooted in canonical X0.
    Finished,
    /// Settle the original interpreter request.
    Pending(dreamvm_interp::InterpError),
    /// Retire a caught incident after restoring the owner.
    FrameworkPanic {
        payload: Box<dyn core::any::Any + Send>,
        displaced: Option<dreamvm_interp::NativeTermControlResult>,
    },
    /// Retire an invalid generated result after restoring the owner.
    ProtocolFailure {
        displaced: Option<dreamvm_interp::NativeTermControlResult>,
    },
}

#[cfg(feature = "scoped-transaction-jit")]
impl SelectedNativeTransactionOutcome {
    pub(crate) fn into_step(self) -> crate::process_kernel::NativeStepOutcome {
        use crate::process_kernel::NativeStepOutcome;
        match self {
            Self::ContinueBytecode => NativeStepOutcome::ContinueBytecode,
            Self::Finished => NativeStepOutcome::TransactionFinished,
            Self::Pending(error) => NativeStepOutcome::Pending(error),
            Self::FrameworkPanic { payload, displaced } => {
                NativeStepOutcome::FrameworkPanic { payload, displaced }
            }
            Self::ProtocolFailure { displaced } => NativeStepOutcome::ProtocolFailure { displaced },
        }
    }
}

impl<'store> SelectedNativeRunResult<'store> {
    /// Return the original lease and its published control outcome.
    pub fn new(lease: SelectedNativeRunLease<'store>, outcome: SelectedNativeOutcome) -> Self {
        Self { lease, outcome }
    }

    pub(crate) fn into_parts(self) -> (RunLease<'store>, SelectedNativeOutcome) {
        (self.lease.into_inner(), self.outcome)
    }
}

#[cfg(feature = "beam")]
impl crate::process_kernel::ProcessKernel {
    /// Extract through the original Task, then retire after its loan ends.
    pub(crate) fn retire_marked_native_callers(
        &mut self,
        pid: &dreamvm_term::Pid,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        while let Some(Some(retired)) =
            self.with_beam_task_mut(pid, |task| task.take_retired_native_caller())
        {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired)))?;
        }
        Ok(())
    }
}

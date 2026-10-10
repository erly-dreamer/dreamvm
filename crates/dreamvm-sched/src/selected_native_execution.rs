//! Native execution borrows the scheduler's original withdrawn resident.

use std::sync::Arc;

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
}

impl<'store> SelectedNativeRunLease<'store> {
    pub(crate) fn new(lease: RunLease<'store>, environment: Arc<crate::Environment>) -> Self {
        Self { lease, environment }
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

    /// Borrow typed integer state under the original process heap scope.
    ///
    /// # Errors
    ///
    /// Returns refusal if the original request no longer names this active
    /// BEAM resident, its generation, or its installed call entry.
    pub fn with_native_local_call_entry<R>(
        &mut self,
        request: &dreamvm_interp::NativeLocalCallEntryRequest,
        callback: impl for<'loan, 'heap> FnOnce(
            dreamvm_interp::NativeLocalCallLoan<'loan, 'heap, crate::LatencyPolicy>,
        ) -> R,
    ) -> Result<R, SelectedNativeLoanRefusal> {
        self.lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, _store, _resident) = scope.into_parts();
                task.interp
                    .with_native_local_call_entry(request, &mut heap_scope, callback)
                    .map_err(SelectedNativeLoanRefusal::Entry)
            })
            .map_err(|_| SelectedNativeLoanRefusal::NotBeam)?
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
}

/// Suspended native control; all term words remain in interpreter roots.
#[doc(hidden)]
pub trait SelectedNativeContinuation: Send + Sync {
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
pub enum SelectedNativeOutcome {
    /// Resume ordinary bytecode at the original installed continuation.
    ContinueBytecode,
    /// Yield after publishing the complete current and parent roots.
    Yield(Box<dyn SelectedNativeContinuation>),
    /// Generated execution violates its independently checked packet contract.
    ProtocolFailure,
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

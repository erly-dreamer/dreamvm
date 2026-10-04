//! Purpose-specific ownership for a selected custom tracer callback cohort.

use std::sync::Arc;

use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;

use crate::{NifCallOutcome, NifCallTermDocument, NifResourceCallbackEnv};

/// Mandatory OTP custom tracer callback selected from one loaded generation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedTracerCallbackOperation {
    /// Invoke `enabled/3` with `[Tag, State, Tracee]`.
    Enabled,
    /// Invoke `trace/5` with `[Tag, State, Tracee, Message, Options]`.
    Trace,
}

/// Admission failure before callback invocation or target publication.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedTraceAdmissionFailure {
    /// The owning code server has closed.
    Closed,
    /// The requested VM differs from the cohort's owning VM.
    ForeignVm,
    /// The exact admitted code generation no longer qualifies.
    StaleGeneration,
    /// Arguments do not match the selected callback's declared arity.
    InvalidArguments,
}

/// Callback completion or a pre-invocation refusal, with cleanup panic ownership.
#[doc(hidden)]
pub type SelectedTracerCallbackResult =
    std::thread::Result<Result<NifCallOutcome, SelectedTraceAdmissionFailure>>;

/// Scoped publication completion with cleanup panic ownership.
#[doc(hidden)]
pub type SelectedTracePublicationResult =
    std::thread::Result<Result<(), SelectedTraceAdmissionFailure>>;

/// Exact code permission and callable ownership for one tracer admission cohort.
///
/// A concrete runtime implementation retains one move-only code permission and
/// its exact loaded callback generation. Shared references extend that single
/// permission's lifetime through queued and active target work, including caller
/// cancellation. They neither mint another permission nor create a module cache.
///
/// The cohort owns no tracer State, resident word, process heap or caller PID.
/// Arguments retain their separate canonical semantic ownership. Final owning
/// retirement and acknowledgement happen outside registry and resident guards.
#[doc(hidden)]
pub trait SelectedTraceAdmissionCohort: Send + Sync {
    /// Borrow a selected callback module, or `None` for admission before selection.
    fn module(&self) -> Option<&Atom>;

    /// Qualify an old tracer module under this transaction's existing permission.
    ///
    /// `None` means no loaded callback can validate the old association, which
    /// OTP treats as removed. This never acquires a second code permission.
    ///
    /// # Errors
    ///
    /// Returns a closed-code or VM refusal without invoking a callback.
    fn qualify_old_module(
        &self,
        module: &Atom,
    ) -> Result<Option<Arc<dyn SelectedTraceAdmissionCohort>>, SelectedTraceAdmissionFailure>;

    /// Retire an owning reference outside guards and before its acknowledgement.
    ///
    /// Shared references retain the same transaction. Final explicit retirement
    /// releases its permission and returns the first cleanup incident intact.
    ///
    /// # Errors
    ///
    /// Returns the first owning-retirement or notification panic payload.
    fn retire(self: Arc<Self>) -> std::thread::Result<()>;

    /// Invoke the selected callback once, outside code, trace and resident guards.
    ///
    /// The supplied VM environment has no calling process. Refusal occurs before
    /// invocation; completed effects and outcomes must be retained across later
    /// retries, never replayed. Cleanup panic payloads remain owned by the caller.
    ///
    /// # Errors
    ///
    /// Returns a VM, code, or arity refusal before invocation, or an owned
    /// cleanup panic payload from the admitted callback boundary.
    fn invoke(
        &self,
        operation: SelectedTracerCallbackOperation,
        environment: &mut dyn NifResourceCallbackEnv,
        arguments: &[Arc<NifCallTermDocument>],
    ) -> SelectedTracerCallbackResult;

    /// Lend current-code publication exclusion to one scoped target transaction.
    ///
    /// Verify the exact VM, live permission and current generation before calling
    /// `publication` exactly once. Retain code exclusion until it returns. The
    /// closure may publish its already prepared target transaction, but must not
    /// invoke user callbacks or suspend. On refusal it is not called. This method
    /// exposes neither a code owner nor a scalar approval reusable after return.
    ///
    /// # Errors
    ///
    /// Returns a VM or code refusal before publication, or a panic payload from
    /// the scoped transaction. A transaction that publishes cannot be replayed.
    fn with_publication_permission(
        &self,
        vm: &VmIdentityDomain,
        publication: &mut dyn FnMut(),
    ) -> SelectedTracePublicationResult;
}

/// Move-only callback ownership between a meta call's probes and match program.
///
/// The concrete owner is the existing event, including its exact loaded
/// generation, resource capability, State and completed probe outcomes. It owns
/// no resident words. Moving it through the interpreter does not requalify or
/// clone a callback cohort. It must retire outside code and resident guards.
#[doc(hidden)]
pub trait SelectedMetaTraceCallbackOwner: Send {
    /// Emit once after the accepted probes and match evaluation.
    ///
    /// # Errors
    /// Returns a typed refusal before invocation or an owned callback incident.
    fn emit_trace(
        &mut self,
        environment: &mut dyn NifResourceCallbackEnv,
        arguments: &[Arc<NifCallTermDocument>; 5],
    ) -> SelectedTracerCallbackResult;

    /// Retire the sole event owner after every runtime guard has ended.
    ///
    /// # Errors
    /// Returns the first cleanup incident after attempting all owned cleanup.
    fn retire(self: Box<Self>) -> std::thread::Result<()>;
}

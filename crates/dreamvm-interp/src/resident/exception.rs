//! Resident exception materialization and settlement.

use crate::*;

/// Heap-independent public result of one selected uncaught exception.
///
/// The dying process detaches the reason and materialized stacktrace under its
/// complete root inventory before owner exit begins. The scheduler retains
/// this package through physical close and exposes it in its completed-run
/// error. Interpreter and scheduler entry APIs expose the same package through
/// [`InterpError::OwnedUncaughtException`]. No process word, heap owner, or
/// resident capability crosses that terminal.
#[doc(hidden)]
#[derive(Clone)]
pub struct OwnedUncaughtException {
    class: dreamvm_error::Class,
    flags: ExceptionFlags,
    reason: OwnedTerm,
    stacktrace: OwnedTerm,
}

impl core::fmt::Debug for OwnedUncaughtException {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("OwnedUncaughtException")
            .field("class", &self.class)
            .field("flags", &self.flags)
            .field("reason", &self.reason)
            .field("stacktrace", &self.stacktrace)
            .finish()
    }
}

impl OwnedUncaughtException {
    /// Join the exact detached public exception roles selected by unwind.
    #[must_use]
    pub fn new(
        class: dreamvm_error::Class,
        flags: ExceptionFlags,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
    ) -> Self {
        Self {
            class,
            flags,
            reason,
            stacktrace,
        }
    }

    /// Exception class observed at the process boundary.
    #[must_use]
    pub fn class(&self) -> dreamvm_error::Class {
        self.class
    }

    /// Packed OTP exception flags retained by the terminal.
    #[must_use]
    pub fn flags(&self) -> ExceptionFlags {
        self.flags
    }

    /// Exact heap-independent reason.
    pub fn reason(&self) -> &OwnedTerm {
        &self.reason
    }

    /// Exact heap-independent materialized stacktrace.
    pub fn stacktrace(&self) -> &OwnedTerm {
        &self.stacktrace
    }

    /// Consume the public terminal into its semantic roles.
    pub fn into_parts(self) -> (dreamvm_error::Class, ExceptionFlags, OwnedTerm, OwnedTerm) {
        (self.class, self.flags, self.reason, self.stacktrace)
    }
}

/// Failure to preserve one atomic resident-exception publication.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentExceptionMaterializationFailure {
    /// The request no longer names the pending resident installation.
    #[error("stale resident-exception materialization request")]
    StaleRequest,
    /// The process consumed every nonwrapping request generation.
    #[error("resident-exception materialization generation exhausted")]
    GenerationExhausted,
    /// The complete semantic build plan could not be prepared.
    #[error("resident-exception build plan could not be prepared")]
    BuildPlan,
    /// The complete scheduler root inventory could not be admitted.
    #[error("resident-exception root inventory admission failed")]
    RootInventory,
    /// The prepared exception transaction could not commit.
    #[error("resident-exception term install failed")]
    HeapInstall,
    /// The committed private role tuple could not be projected completely.
    #[error("resident-exception role projection failed")]
    RoleProjection,
}

#[doc(hidden)]
pub struct ResidentExceptionRootSelection {
    pub(crate) kind: ResidentExceptionRootSelectionKind,
}

pub(crate) enum ResidentExceptionRootSelectionKind {
    XPrefix(usize),
    Register(Register),
    CallFun {
        argument_count: usize,
        fun_register: Option<Register>,
    },
    Activated {
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    },
    GetMapElementsSource {
        generation: core::num::NonZeroU64,
        root_ordinal: usize,
    },
    GetMapElementsActivated {
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    },
    MapQueryBif {
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        resident_roles: Box<[usize]>,
        activated_values: Box<[ModuleValue]>,
    },
    MapUpdateRoot {
        generation: core::num::NonZeroU64,
        failure: ResidentMapUpdateExceptionKind,
        root_ordinal: usize,
    },
    MapUpdateActivated {
        generation: core::num::NonZeroU64,
        failure: ResidentMapUpdateExceptionKind,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    },
    WritableConstructionRoot {
        generation: core::num::NonZeroU64,
        root_ordinal: usize,
    },
    WritableConstructionActivated {
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    },
    WritableConstructionResolved {
        generation: core::num::NonZeroU64,
    },
}

impl core::fmt::Debug for ResidentExceptionRootSelection {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.kind {
            ResidentExceptionRootSelectionKind::XPrefix(count) => {
                formatter.debug_tuple("XPrefix").field(count).finish()
            }
            ResidentExceptionRootSelectionKind::Register(register) => {
                formatter.debug_tuple("Register").field(register).finish()
            }
            ResidentExceptionRootSelectionKind::CallFun {
                argument_count,
                fun_register,
            } => formatter
                .debug_struct("CallFun")
                .field("argument_count", argument_count)
                .field("fun_register", fun_register)
                .finish(),
            ResidentExceptionRootSelectionKind::Activated { .. } => {
                formatter.write_str("Activated")
            }
            ResidentExceptionRootSelectionKind::GetMapElementsSource {
                generation,
                root_ordinal,
            } => formatter
                .debug_struct("GetMapElementsSource")
                .field("generation", generation)
                .field("root_ordinal", root_ordinal)
                .finish(),
            ResidentExceptionRootSelectionKind::GetMapElementsActivated { generation, .. } => {
                formatter
                    .debug_struct("GetMapElementsActivated")
                    .field("generation", generation)
                    .finish()
            }
            ResidentExceptionRootSelectionKind::MapQueryBif {
                generation,
                resident_roles,
                activated_values,
                ..
            } => formatter
                .debug_struct("MapQueryBif")
                .field("generation", generation)
                .field("resident_roles", resident_roles)
                .field("activated_values", &activated_values.len())
                .finish(),
            ResidentExceptionRootSelectionKind::MapUpdateRoot {
                generation,
                failure,
                root_ordinal,
            } => formatter
                .debug_struct("MapUpdateRoot")
                .field("generation", generation)
                .field("failure", failure)
                .field("root_ordinal", root_ordinal)
                .finish(),
            ResidentExceptionRootSelectionKind::MapUpdateActivated {
                generation,
                failure,
                ..
            } => formatter
                .debug_struct("MapUpdateActivated")
                .field("generation", generation)
                .field("failure", failure)
                .finish(),
            ResidentExceptionRootSelectionKind::WritableConstructionRoot {
                generation,
                root_ordinal,
            } => formatter
                .debug_struct("WritableConstructionRoot")
                .field("generation", generation)
                .field("root_ordinal", root_ordinal)
                .finish(),
            ResidentExceptionRootSelectionKind::WritableConstructionActivated {
                generation,
                ..
            } => formatter
                .debug_struct("WritableConstructionActivated")
                .field("generation", generation)
                .finish(),
            ResidentExceptionRootSelectionKind::WritableConstructionResolved { generation } => {
                formatter
                    .debug_struct("WritableConstructionResolved")
                    .field("generation", generation)
                    .finish()
            }
        }
    }
}

impl ResidentExceptionRootSelection {
    fn x_prefix(count: usize) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::XPrefix(count),
        }
    }

    fn register(register: Register) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::Register(register),
        }
    }

    fn call_fun(argument_count: usize, fun_register: Option<Register>) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::CallFun {
                argument_count,
                fun_register,
            },
        }
    }

    fn activated(owner: ExecutionModuleDispatchBorrow, value: ModuleValue) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::Activated { owner, value },
        }
    }

    fn get_map_elements_source(generation: core::num::NonZeroU64, root_ordinal: usize) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::GetMapElementsSource {
                generation,
                root_ordinal,
            },
        }
    }

    fn get_map_elements_activated(
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    ) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::GetMapElementsActivated {
                generation,
                owner,
                value,
            },
        }
    }

    fn map_query_bif(
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        resident_roles: Box<[usize]>,
        activated_values: Box<[ModuleValue]>,
    ) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::MapQueryBif {
                generation,
                owner,
                resident_roles,
                activated_values,
            },
        }
    }

    pub(crate) fn map_update_root(
        generation: core::num::NonZeroU64,
        failure: ResidentMapUpdateExceptionKind,
        root_ordinal: usize,
    ) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::MapUpdateRoot {
                generation,
                failure,
                root_ordinal,
            },
        }
    }

    pub(crate) fn map_update_activated(
        generation: core::num::NonZeroU64,
        failure: ResidentMapUpdateExceptionKind,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    ) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::MapUpdateActivated {
                generation,
                failure,
                owner,
                value,
            },
        }
    }

    pub(crate) fn writable_construction_root(
        generation: core::num::NonZeroU64,
        root_ordinal: usize,
    ) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::WritableConstructionRoot {
                generation,
                root_ordinal,
            },
        }
    }

    pub(crate) fn writable_construction_activated(
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
    ) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::WritableConstructionActivated {
                generation,
                owner,
                value,
            },
        }
    }

    pub(crate) fn writable_construction_resolved(generation: core::num::NonZeroU64) -> Self {
        Self {
            kind: ResidentExceptionRootSelectionKind::WritableConstructionResolved { generation },
        }
    }

    /// Exact X prefix selected from the complete resident inventory.
    #[must_use]
    pub fn x_prefix_count(&self) -> Option<usize> {
        match &self.kind {
            ResidentExceptionRootSelectionKind::XPrefix(count) => Some(*count),
            ResidentExceptionRootSelectionKind::Register(_)
            | ResidentExceptionRootSelectionKind::CallFun { .. }
            | ResidentExceptionRootSelectionKind::Activated { .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsSource { .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsActivated { .. }
            | ResidentExceptionRootSelectionKind::MapQueryBif { .. }
            | ResidentExceptionRootSelectionKind::MapUpdateRoot { .. }
            | ResidentExceptionRootSelectionKind::MapUpdateActivated { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionRoot { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionActivated { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionResolved { .. } => None,
        }
    }

    /// Exact register selected from the complete resident inventory.
    #[must_use]
    pub fn register_coordinate(&self) -> Option<Register> {
        match &self.kind {
            ResidentExceptionRootSelectionKind::Register(register) => Some(*register),
            ResidentExceptionRootSelectionKind::XPrefix(_)
            | ResidentExceptionRootSelectionKind::CallFun { .. }
            | ResidentExceptionRootSelectionKind::Activated { .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsSource { .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsActivated { .. }
            | ResidentExceptionRootSelectionKind::MapQueryBif { .. }
            | ResidentExceptionRootSelectionKind::MapUpdateRoot { .. }
            | ResidentExceptionRootSelectionKind::MapUpdateActivated { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionRoot { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionActivated { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionResolved { .. } => None,
        }
    }

    /// Ordered call arguments and the separately retained fun coordinate.
    ///
    /// `None` represents a valid but never-written X register, whose lexical
    /// value is nil and therefore has no physical root inventory ordinal.
    #[must_use]
    pub fn call_fun_coordinates(&self) -> Option<(usize, Option<Register>)> {
        match &self.kind {
            ResidentExceptionRootSelectionKind::CallFun {
                argument_count,
                fun_register,
            } => Some((*argument_count, *fun_register)),
            ResidentExceptionRootSelectionKind::XPrefix(_)
            | ResidentExceptionRootSelectionKind::Register(_)
            | ResidentExceptionRootSelectionKind::Activated { .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsSource { .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsActivated { .. }
            | ResidentExceptionRootSelectionKind::MapQueryBif { .. }
            | ResidentExceptionRootSelectionKind::MapUpdateRoot { .. }
            | ResidentExceptionRootSelectionKind::MapUpdateActivated { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionRoot { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionActivated { .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionResolved { .. } => None,
        }
    }

    /// Exact retained GetMapElements source holder selected for `badmatch`.
    #[must_use]
    pub fn get_map_elements_source_generation(&self) -> Option<core::num::NonZeroU64> {
        match &self.kind {
            ResidentExceptionRootSelectionKind::GetMapElementsSource { generation, .. }
            | ResidentExceptionRootSelectionKind::GetMapElementsActivated { generation, .. }
            | ResidentExceptionRootSelectionKind::MapQueryBif { generation, .. } => {
                Some(*generation)
            }
            _ => None,
        }
    }

    /// Holder-local root ordinal for a resident GetMapElements source.
    #[must_use]
    pub fn get_map_elements_source_root_ordinal(&self) -> Option<usize> {
        match &self.kind {
            ResidentExceptionRootSelectionKind::GetMapElementsSource { root_ordinal, .. } => {
                Some(*root_ordinal)
            }
            _ => None,
        }
    }

    /// Holder-local resident roles retained for one selected map-BIF frame.
    #[must_use]
    pub fn map_query_bif_resident_roles(&self) -> Option<&[usize]> {
        match &self.kind {
            ResidentExceptionRootSelectionKind::MapQueryBif { resident_roles, .. } => {
                Some(resident_roles)
            }
            _ => None,
        }
    }

    /// Exact map-update failure holder retained until this exception settles.
    #[must_use]
    pub fn map_update_generation(&self) -> Option<core::num::NonZeroU64> {
        match self.kind {
            ResidentExceptionRootSelectionKind::MapUpdateRoot { generation, .. }
            | ResidentExceptionRootSelectionKind::MapUpdateActivated { generation, .. } => {
                Some(generation)
            }
            _ => None,
        }
    }

    /// Holder-local root ordinal selected as a map-update offender.
    #[must_use]
    pub fn map_update_root_ordinal(&self) -> Option<usize> {
        match self.kind {
            ResidentExceptionRootSelectionKind::MapUpdateRoot { root_ordinal, .. } => {
                Some(root_ordinal)
            }
            _ => None,
        }
    }

    pub(crate) fn map_update_failure(&self) -> Option<ResidentMapUpdateExceptionKind> {
        match self.kind {
            ResidentExceptionRootSelectionKind::MapUpdateRoot { failure, .. }
            | ResidentExceptionRootSelectionKind::MapUpdateActivated { failure, .. } => {
                Some(failure)
            }
            _ => None,
        }
    }

    /// Exact writable holder retained until this exception terminal settles.
    #[must_use]
    pub fn writable_construction_generation(&self) -> Option<core::num::NonZeroU64> {
        match self.kind {
            ResidentExceptionRootSelectionKind::WritableConstructionRoot { generation, .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionActivated {
                generation,
                ..
            }
            | ResidentExceptionRootSelectionKind::WritableConstructionResolved { generation } => {
                Some(generation)
            }
            _ => None,
        }
    }

    /// Holder-local root ordinal selected as the binary failure offender.
    #[must_use]
    pub fn writable_construction_root_ordinal(&self) -> Option<usize> {
        match self.kind {
            ResidentExceptionRootSelectionKind::WritableConstructionRoot {
                root_ordinal, ..
            } => Some(root_ordinal),
            _ => None,
        }
    }

    /// Prepare an exact activated source, if this request carries one.
    ///
    /// # Errors
    ///
    /// Reports storage refusal or rejected activated-image coordinates under
    /// the supplied term-domain lease. A request without literals returns `None`.
    pub fn prepare_activated_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<Option<PreparedModuleLiteralValueBatch>, ModuleLiteralValueBatchPreparationRejection>
    {
        if let ResidentExceptionRootSelectionKind::MapQueryBif {
            owner,
            activated_values,
            ..
        } = &self.kind
        {
            if activated_values.is_empty() {
                return Ok(None);
            }
            return prepare_resident_module_literal_batch(
                owner,
                None,
                activated_values.iter().copied().map(|value| {
                    ResidentActivatedOperandCoordinate::Literal {
                        owner: ResidentActivatedOperandOwner::Execution,
                        value,
                    }
                }),
                lease,
            )
            .map(Some);
        }
        let (owner, value) = match &self.kind {
            ResidentExceptionRootSelectionKind::Activated { owner, value }
            | ResidentExceptionRootSelectionKind::GetMapElementsActivated {
                owner, value, ..
            }
            | ResidentExceptionRootSelectionKind::MapUpdateActivated { owner, value, .. }
            | ResidentExceptionRootSelectionKind::WritableConstructionActivated {
                owner,
                value,
                ..
            } => (owner, *value),
            _ => return Ok(None),
        };
        let coordinates = [ResidentActivatedOperandCoordinate::Literal {
            owner: ResidentActivatedOperandOwner::Execution,
            value,
        }];
        prepare_resident_module_literal_batch(owner, None, coordinates.iter().copied(), lease)
            .map(Some)
    }
}

/// Typed pre-side-effect request for one complete resident exception.
#[doc(hidden)]
#[must_use = "an exception request must publish or terminate the resident"]
pub struct ResidentExceptionMaterializationRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) roots: Option<ResidentExceptionRootSelection>,
    pub(crate) metadata: Option<ResidentExceptionInstallMetadata>,
    pub(crate) plan: Option<PreparedTermBuildPlan>,
    pub(crate) retry_writable_initialization: bool,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl core::fmt::Debug for ResidentExceptionMaterializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentExceptionMaterializationRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("roots", &self.roots)
            .finish_non_exhaustive()
    }
}

impl ResidentExceptionMaterializationRequest {
    /// Whether retry must preserve a missing selected map-query holder.
    #[must_use]
    pub fn retains_get_map_elements(&self) -> bool {
        self.roots
            .as_ref()
            .is_some_and(|roots| roots.get_map_elements_source_generation().is_some())
    }

    /// Whether retry must preserve a failed writable-construction holder.
    #[must_use]
    pub fn retains_writable_construction(&self) -> bool {
        self.roots
            .as_ref()
            .is_some_and(|roots| roots.writable_construction_generation().is_some())
    }

    /// Whether retry must preserve a failed map-update holder.
    #[must_use]
    pub fn retains_map_update(&self) -> bool {
        self.roots
            .as_ref()
            .is_some_and(|roots| roots.map_update_generation().is_some())
    }

    /// Whether allocation retry must rebuild a rootless BsInit system limit.
    #[must_use]
    pub const fn retries_writable_initialization(&self) -> bool {
        self.retry_writable_initialization
    }

    /// Move the complete lower inputs into the scheduler terminal.
    ///
    /// # Panics
    ///
    /// Panics if the root selection, build plan, or metadata was already
    /// extracted from this materialization request.
    pub fn into_term_build_parts(
        mut self,
    ) -> (
        Self,
        ResidentExceptionRootSelection,
        PreparedTermBuildPlan,
        ResidentExceptionInstallMetadata,
    ) {
        let roots = self
            .roots
            .take()
            .expect("an exception request releases its root selection once");
        let plan = self
            .plan
            .take()
            .expect("an exception request releases its build plan once");
        let metadata = self
            .metadata
            .take()
            .expect("an exception request releases its metadata once");
        (self, roots, plan, metadata)
    }
}

pub(crate) struct PendingResidentExceptionMaterialization {
    pub(crate) generation: core::num::NonZeroU64,
    resume_ip: usize,
    retire_get_map_elements: Option<core::num::NonZeroU64>,
    retire_map_update: Option<core::num::NonZeroU64>,
    map_update_failure: Option<ResidentMapUpdateExceptionKind>,
    pub(crate) retire_writable_construction: Option<core::num::NonZeroU64>,
    pub(crate) retry_writable_initialization: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum ResidentCallFunExceptionKind {
    BadFun,
    BadArity,
}

/// Failure to preserve one atomic resident-exception catch unwind.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentExceptionUnwindFailure {
    /// The request no longer names the installed exception and catch frame.
    #[error("stale resident-exception unwind request")]
    StaleRequest,
    /// The process consumed every nonwrapping request generation.
    #[error("resident-exception unwind generation exhausted")]
    GenerationExhausted,
    /// The symbolic caught-result plan could not be prepared.
    #[error("resident-exception unwind plan could not be prepared")]
    BuildPlan,
    /// The complete exception-root inventory could not be admitted.
    #[error("resident-exception unwind root inventory admission failed")]
    RootInventory,
    /// The caught-result heap transaction could not commit.
    #[error("resident-exception unwind term build failed")]
    HeapInstall,
    /// The committed caught-result tuple could not be projected completely.
    #[error("resident-exception unwind result projection failed")]
    ResultProjection,
    /// The complete uncaught terminal cohort could not detach atomically.
    #[error("resident-exception uncaught terminal detach failed")]
    TerminalDetach,
}

/// Successful terminal selected by one resident-exception unwind.
#[doc(hidden)]
pub enum ResidentExceptionUnwindDisposition {
    /// A live catch frame atomically received X0 through X3.
    Caught(Option<ResidentCaughtExceptionFromTerminal>),
    /// No catch frame survived, so every escaping role is heap-independent.
    Uncaught(ResidentExceptionUncaughtTerminal),
}

/// Heap-independent exception trace work that precedes one caught handler.
///
/// The caught register tuple is already installed, but the handler may not
/// execute until the scheduler settles every call-entry mark. The value is
/// detached once from the same unwind transaction and cloned immutably for
/// each destination-neutral trace recipe.
#[doc(hidden)]
pub struct ResidentCaughtExceptionFromTerminal {
    class: dreamvm_error::Class,
    value: OwnedTerm,
    marks: Box<[ResidentExceptionFromMark]>,
}

impl ResidentCaughtExceptionFromTerminal {
    /// Consume the terminal into its scalar class, exact value owner, and
    /// allocation-neutral call-entry mark sequence.
    pub fn into_parts(
        self,
    ) -> (
        dreamvm_error::Class,
        OwnedTerm,
        Box<[ResidentExceptionFromMark]>,
    ) {
        (self.class, self.value, self.marks)
    }
}

/// Purpose-shaped heap-independent package for one uncaught exception.
///
/// The ordered cohort contains the original reason, materialized stacktrace,
/// and final OTP exit reason. Compound roles share one immutable Fragment
/// backing, which preserves aliases across reporting and signal fanout.
#[doc(hidden)]
pub struct ResidentExceptionUncaughtTerminal {
    class: dreamvm_error::Class,
    flags: ExceptionFlags,
    terms: dreamvm_term::OwnedTermCohort,
    exception_from: Box<[ResidentExceptionFromMark]>,
}

impl core::fmt::Debug for ResidentExceptionUncaughtTerminal {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentExceptionUncaughtTerminal")
            .field("class", &self.class)
            .field("flags", &self.flags)
            .finish_non_exhaustive()
    }
}

impl ResidentExceptionUncaughtTerminal {
    fn new(
        class: dreamvm_error::Class,
        flags: ExceptionFlags,
        terms: dreamvm_term::OwnedTermCohort,
        exception_from: Box<[ResidentExceptionFromMark]>,
    ) -> Self {
        assert_eq!(
            terms.len(),
            3,
            "a validated uncaught terminal retains every named term role"
        );
        Self {
            class,
            flags,
            terms,
            exception_from,
        }
    }

    /// Whether call-entry exception trace work must settle before owner exit.
    #[must_use]
    pub fn has_exception_from_marks(&self) -> bool {
        !self.exception_from.is_empty()
    }

    /// Consume the terminal into its exact named semantic roles.
    ///
    /// # Panics
    ///
    /// Panics if the validated terminal does not retain its reason, stacktrace,
    /// and exit reason cohort, violating its constructor invariant.
    pub fn into_parts(
        self,
    ) -> (
        dreamvm_error::Class,
        ExceptionFlags,
        dreamvm_term::OwnedTerm,
        dreamvm_term::OwnedTerm,
        dreamvm_term::OwnedTerm,
        Box<[ResidentExceptionFromMark]>,
    ) {
        let mut terms = self.terms.into_terms();
        let value = terms
            .next()
            .expect("an uncaught terminal retains its reason role");
        let stacktrace = terms
            .next()
            .expect("an uncaught terminal retains its stacktrace role");
        let exit_reason = terms
            .next()
            .expect("an uncaught terminal retains its exit-reason role");
        debug_assert!(terms.next().is_none());
        (
            self.class,
            self.flags,
            value,
            stacktrace,
            exit_reason,
            self.exception_from,
        )
    }
}

#[derive(Clone)]
pub(crate) struct ResidentStacktraceFrame {
    pub(crate) module: Atom,
    pub(crate) function: Atom,
    pub(crate) arity: i64,
    pub(crate) file: Option<String>,
    pub(crate) line: u32,
}

/// Normalize the boot driver's captured frame tail to OTP's init chain.
/// The caller reserves the complete depth before capture. Supplied traces do
/// not pass through this operation.
pub(crate) fn normalize_captured_boot_tail<T>(
    frames: &mut Vec<T>,
    cap: usize,
    is_frame: impl Fn(&T, &str, &str, i64) -> bool,
    init_frame: impl Fn(&str, i64) -> T,
) {
    let n = frames.len();
    if n < 2
        || !is_frame(&frames[n - 1], "dreamvm_boot_driver", "eval_script", 2)
        || !is_frame(&frames[n - 2], "dreamvm_boot_driver", "handle_apply", 3)
    {
        return;
    }
    frames.truncate(n - 2);
    if frames
        .last()
        .is_some_and(|frame| is_frame(frame, "dreamvm_boot_driver", "eval", 1))
    {
        frames.pop();
    }
    if frames
        .last()
        .is_some_and(|frame| is_frame(frame, "erl_eval", "do_eval_str", 1))
    {
        frames.pop();
    }
    for (function, arity) in [("start_it", 1), ("start_em", 1), ("do_boot", 3)] {
        if frames.len() == cap {
            break;
        }
        frames.push(init_frame(function, arity));
    }
}

/// Exact retained call-entry trace mark selected for exception publication.
pub struct ResidentExceptionFromMark {
    frame_index: usize,
    route_index: usize,
    mark: dreamvm_bif_erlang::trace::SelectedExceptionFromTraceMark,
}

impl ResidentExceptionFromMark {
    /// Consume the exact call-entry provider snapshot without exposing roots.
    #[must_use]
    pub fn into_provider_mark(self) -> dreamvm_bif_erlang::trace::SelectedExceptionFromTraceMark {
        self.mark
    }
}

/// Typed pre-side-effect request for one caught resident exception.
#[doc(hidden)]
#[must_use = "an unwind request must publish or terminate the resident"]
pub struct ResidentExceptionUnwindRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) exception_root_count: usize,
    pub(crate) class: dreamvm_error::Class,
    pub(crate) flags: ExceptionFlags,
    pub(crate) target: ResidentExceptionUnwindTarget,
    pub(crate) exception_trace_start: usize,
    pub(crate) exception_trace_mark_count: usize,
    pub(crate) exception_trace_marks: Vec<ResidentExceptionFromMark>,
    pub(crate) plan: Option<PreparedTermBuildPlan>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

pub(crate) enum ResidentExceptionUnwindTarget {
    Caught {
        handler_ip: usize,
        handler_owner: Option<ExecutionModuleOwner>,
        target_call_depth: usize,
        target_y_depth: usize,
        target_stack_words: usize,
    },
    Uncaught,
}

pub(crate) fn resident_catch_handler_builds_value(
    instructions: &[Instruction],
    handler_ip: usize,
) -> Option<bool> {
    instructions
        .get(handler_ip..)?
        .iter()
        .find(|instruction| {
            !matches!(
                instruction,
                Instruction::Label { .. }
                    | Instruction::Line { .. }
                    | Instruction::DebugLine { .. }
            )
        })
        .map(|instruction| matches!(instruction, Instruction::CatchEnd { .. }))
}

#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[must_use]
pub fn test_resident_catch_handler_builds_value(
    instructions: &[Instruction],
    handler_ip: usize,
) -> Option<bool> {
    resident_catch_handler_builds_value(instructions, handler_ip)
}

impl core::fmt::Debug for ResidentExceptionUnwindRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentExceptionUnwindRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("exception_root_count", &self.exception_root_count)
            .field(
                "exception_trace_mark_count",
                &self.exception_trace_mark_count,
            )
            .field(
                "uncaught",
                &matches!(&self.target, ResidentExceptionUnwindTarget::Uncaught),
            )
            .finish_non_exhaustive()
    }
}

impl ResidentExceptionUnwindRequest {
    /// Move the complete lower inputs into the scheduler terminal.
    ///
    /// # Panics
    ///
    /// Panics if this request's unwind build plan was already extracted.
    pub fn into_term_build_parts(mut self) -> (Self, usize, PreparedTermBuildPlan) {
        let root_count = self.exception_root_count;
        let plan = self
            .plan
            .take()
            .expect("an exception unwind releases its build plan once");
        (self, root_count, plan)
    }

    /// Whether this request must detach an uncaught terminal before retirement.
    #[must_use]
    pub fn is_uncaught(&self) -> bool {
        matches!(&self.target, ResidentExceptionUnwindTarget::Uncaught)
    }

    /// Whether caught unwind must detach its immutable exception value for
    /// one or more pre-armed `exception_from` events.
    #[must_use]
    pub fn has_exception_from_marks(&self) -> bool {
        self.exception_trace_mark_count != 0
    }
}

pub(crate) struct PendingResidentExceptionUnwind {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) handler_ip: Option<usize>,
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn request_resident_exception_materialization(
        &mut self,
        roots: ResidentExceptionRootSelection,
        plan: PreparedTermBuildPlan,
        metadata: ResidentExceptionInstallMetadata,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        if self.exception.is_some()
            || self
                .cold
                .pending_resident_exception_materialization
                .is_some()
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        if let Some(count) = roots.x_prefix_count()
            && count > self.x_regs.len()
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        if let Some(register) = roots.register_coordinate() {
            let available = match register {
                Register::X(index) => usize::from(index) < self.x_regs.len(),
                Register::Y(index) => usize::from(index) < self.y_top,
            };
            if !available {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
        }
        if let Some((argument_count, fun_register)) = roots.call_fun_coordinates() {
            if argument_count > self.x_regs.len() {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
            if let Some(register) = fun_register {
                let available = match register {
                    Register::X(index) => usize::from(index) < self.x_regs.len(),
                    Register::Y(index) => usize::from(index) < self.y_top,
                };
                if !available {
                    return Err(ResidentExceptionMaterializationFailure::StaleRequest);
                }
            }
        }
        let retire_get_map_elements = roots.get_map_elements_source_generation();
        if let Some(expected) = retire_get_map_elements {
            let holder = self
                .resident_get_map_elements
                .as_deref()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
            let source_matches = match (&roots.kind, holder.source) {
                (
                    ResidentExceptionRootSelectionKind::GetMapElementsSource {
                        generation,
                        root_ordinal,
                    },
                    ResidentMapUpdateOperandLocus::Resident(ordinal),
                ) => *generation == expected && *root_ordinal == ordinal,
                (
                    ResidentExceptionRootSelectionKind::GetMapElementsActivated {
                        generation,
                        owner,
                        value,
                    },
                    ResidentMapUpdateOperandLocus::Activated(ordinal),
                ) => {
                    *generation == expected
                        && holder.owner.same_dispatch_owner(owner)
                        && holder.activated_values.get(ordinal) == Some(value)
                }
                (
                    ResidentExceptionRootSelectionKind::MapQueryBif {
                        generation,
                        owner,
                        resident_roles,
                        activated_values,
                    },
                    _,
                ) => {
                    *generation == expected
                        && holder.map_query_bif_exception_roots_match(
                            owner,
                            resident_roles,
                            activated_values,
                        )
                }
                _ => false,
            };
            if holder.generation != expected
                || !source_matches
                || self
                    .validate_get_map_elements_exception_holder(expected)
                    .is_err()
            {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
        }
        let retire_map_update = roots.map_update_generation();
        let map_update_failure = roots.map_update_failure();
        if retire_map_update.is_some() != map_update_failure.is_some() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        if let (Some(expected), Some(failure)) = (retire_map_update, map_update_failure) {
            let holder = self
                .resident_map_update
                .as_deref()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
            if holder.generation != expected
                || holder.resume_ip != self.ip
                || holder.fail != Label::NO_FAIL
                || holder.fail_ip.is_some()
                || !holder.failure_is_clean()
            {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
            let offender = holder
                .failure_locus(failure)
                .map_err(|_| ResidentExceptionMaterializationFailure::StaleRequest)?;
            let matches = match (&roots.kind, offender) {
                (
                    ResidentExceptionRootSelectionKind::MapUpdateRoot {
                        generation,
                        failure: selected_failure,
                        root_ordinal,
                    },
                    ResidentMapUpdateOperandLocus::Resident(ordinal),
                ) => {
                    *generation == expected
                        && *selected_failure == failure
                        && *root_ordinal == ordinal
                        && ordinal
                            < holder
                                .roots
                                .len()
                                .checked_add(holder.semantic_roots.len())
                                .ok_or(ResidentExceptionMaterializationFailure::RootInventory)?
                }
                (
                    ResidentExceptionRootSelectionKind::MapUpdateActivated {
                        generation,
                        failure: selected_failure,
                        owner,
                        value,
                    },
                    ResidentMapUpdateOperandLocus::Activated(ordinal),
                ) => {
                    *generation == expected
                        && *selected_failure == failure
                        && owner.same_dispatch_owner(&holder.owner)
                        && holder.activated_values.get(ordinal) == Some(value)
                }
                _ => false,
            };
            if !matches {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
        }
        let retire_writable_construction = roots.writable_construction_generation();
        if let Some(expected) = retire_writable_construction {
            let holder = self
                .resident_writable_construction
                .as_ref()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
            if holder.generation != expected
                || holder.fail != Label::NO_FAIL
                || !matches!(
                    holder.stage,
                    ResidentWritableConstructionStage::PreAppendFailure { .. }
                        | ResidentWritableConstructionStage::PostAppendFailure { .. }
                )
                || roots
                    .writable_construction_root_ordinal()
                    .is_some_and(|ordinal| ordinal >= holder.roots.len())
            {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
        }
        let generation = self
            .cold
            .next_resident_exception_generation
            .ok_or(ResidentExceptionMaterializationFailure::GenerationExhausted)?;
        let cold = self
            .cold
            .try_ensure_mut()
            .ok_or(ResidentExceptionMaterializationFailure::BuildPlan)?;
        cold.next_resident_exception_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        cold.pending_resident_exception_materialization =
            Some(PendingResidentExceptionMaterialization {
                generation,
                resume_ip: self.ip,
                retire_get_map_elements,
                retire_map_update,
                map_update_failure,
                retire_writable_construction,
                retry_writable_initialization: false,
            });
        Ok(InterpError::ResidentExceptionMaterializationRequested {
            request: ResidentExceptionMaterializationRequest {
                generation,
                resume_ip: self.ip,
                roots: Some(roots),
                metadata: Some(metadata),
                plan: Some(plan),
                retry_writable_initialization: false,
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    pub(crate) fn request_call_fun_exception_materialization(
        &mut self,
        argument_count: usize,
        fun_register: Option<Register>,
        kind: ResidentCallFunExceptionKind,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        if argument_count > self.x_regs.len() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        if let Some(register) = fun_register {
            let available = match register {
                Register::X(index) => usize::from(index) < self.x_regs.len(),
                Register::Y(index) => usize::from(index) < self.y_top,
            };
            if !available {
                return Err(ResidentExceptionMaterializationFailure::StaleRequest);
            }
        }
        if matches!(kind, ResidentCallFunExceptionKind::BadFun) {
            let (roots, root_count) = match fun_register {
                Some(register) => (ResidentExceptionRootSelection::register(register), 1),
                None => (ResidentExceptionRootSelection::x_prefix(0), 0),
            };
            let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                let fun = if root_count > 0 {
                    builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?
                } else {
                    builder.nil()?
                };
                let tag = builder.atom(Atom::known("badfun"))?;
                let reason = builder.tuple(&[tag, fun])?;
                let roles = builder.tuple(&[reason])?;
                builder.select_result(roles)
            })
            .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
            return self.request_resident_exception_materialization(
                roots,
                plan,
                ResidentExceptionInstallMetadata::call_fun_badfun(),
            );
        }
        let fun_local_root = match fun_register {
            Some(Register::X(index)) if usize::from(index) < argument_count => {
                Some(usize::from(index))
            }
            Some(_) => Some(argument_count),
            None => None,
        };
        let fun_is_appended = fun_register.is_some_and(|register| {
            !matches!(register, Register::X(index) if usize::from(index) < argument_count)
        });
        let root_count = argument_count
            .checked_add(usize::from(fun_is_appended))
            .ok_or(ResidentExceptionMaterializationFailure::BuildPlan)?;
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let fun = match fun_local_root {
                Some(ordinal) => builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                None => builder.nil()?,
            };
            let mut arguments = builder.nil()?;
            for ordinal in (0..argument_count).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                arguments = builder.cons(value, arguments)?;
            }
            let call = builder.tuple(&[fun, arguments])?;
            let tag = builder.atom(Atom::known("badarity"))?;
            let reason = builder.tuple(&[tag, call])?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::call_fun(argument_count, fun_register),
            plan,
            ResidentExceptionInstallMetadata::call_fun_badarity(),
        )
    }

    pub(crate) fn request_call_fun_undef_materialization(
        &mut self,
        argument_count: usize,
        fun_register: Register,
        omit_raise_site: bool,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let fun_local_root = match fun_register {
            Register::X(index) if usize::from(index) < argument_count => usize::from(index),
            _ => argument_count,
        };
        let fun_is_appended =
            !matches!(fun_register, Register::X(index) if usize::from(index) < argument_count);
        let root_count = argument_count
            .checked_add(usize::from(fun_is_appended))
            .ok_or(ResidentExceptionMaterializationFailure::BuildPlan)?;
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let fun = builder.existing(
                roots
                    .get(fun_local_root)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut arguments = builder.nil()?;
            for ordinal in (0..argument_count).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                arguments = builder.cons(value, arguments)?;
            }
            let location = builder.nil()?;
            let frame = builder.tuple(&[fun, arguments, location])?;
            let reason = builder.atom(Atom::known("undef"))?;
            let roles = builder.tuple(&[reason, frame])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        let metadata = if omit_raise_site {
            ResidentExceptionInstallMetadata::undef_with_prebuilt_lambda_frame_omitting_raise_site()
        } else {
            ResidentExceptionInstallMetadata::undef_with_prebuilt_lambda_frame()
        };
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::call_fun(argument_count, Some(fun_register)),
            plan,
            metadata,
        )
    }

    pub(crate) fn request_error_atom_materialization(
        &mut self,
        reason: &'static str,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let reason = builder.atom(Atom::known(reason))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(0),
            plan,
            ResidentExceptionInstallMetadata::fresh_reason(dreamvm_error::Class::Error),
        )
    }

    pub(crate) fn request_system_limit_materialization(
        &mut self,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let reason = builder.atom(Atom::known("system_limit"))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(0),
            plan,
            ResidentExceptionInstallMetadata::resume_system_limit(),
        )
    }

    pub(crate) fn request_hibernate3_undef_materialization(
        &mut self,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let plan = PreparedTermBuildPlan::build(3, |builder, roots| {
            let module = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let function = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let args = builder.existing(
                roots
                    .get(2)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let reason = builder.atom(Atom::known("undef"))?;
            let roles = builder.tuple(&[reason, module, function, args])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(3),
            plan,
            ResidentExceptionInstallMetadata::undef_with_synthetic_frame(),
        )
    }

    pub(crate) fn request_synthetic_undef_materialization(
        &mut self,
        module: Atom,
        function: Atom,
        arity: usize,
        omit_raise_site: bool,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        if arity > self.x_regs.len() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                args = builder.cons(value, args)?;
            }
            let reason = builder.atom(Atom::known("undef"))?;
            let module = builder.atom(module)?;
            let function = builder.atom(function)?;
            let roles = builder.tuple(&[reason, module, function, args])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        let metadata = if omit_raise_site {
            ResidentExceptionInstallMetadata::undef_with_synthetic_frame_omitting_raise_site()
        } else {
            ResidentExceptionInstallMetadata::undef_with_synthetic_frame()
        };
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(arity),
            plan,
            metadata,
        )
    }

    pub(crate) fn request_tagged_operand_error_materialization(
        &mut self,
        operand: &Operand,
        owner: ExecutionModuleDispatchBorrow,
        tag: &'static str,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let roots = match operand {
            Operand::Register(register) => ResidentExceptionRootSelection::register(*register),
            Operand::Literal(value) => ResidentExceptionRootSelection::activated(owner, **value),
        };
        let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
            let source = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tag = builder.atom(Atom::known(tag))?;
            let reason = builder.tuple(&[tag, source])?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        let metadata = if tag == "badmatch" {
            ResidentExceptionInstallMetadata::opcode_badmatch()
        } else {
            ResidentExceptionInstallMetadata::fresh_reason(dreamvm_error::Class::Error)
        };
        self.request_resident_exception_materialization(roots, plan, metadata)
    }

    pub(crate) fn request_get_map_elements_badmatch_materialization(
        &mut self,
        generation: core::num::NonZeroU64,
        root_ordinal: usize,
        plan: PreparedTermBuildPlan,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::get_map_elements_source(generation, root_ordinal),
            plan,
            ResidentExceptionInstallMetadata::opcode_badmatch(),
        )
    }

    pub(crate) fn request_get_map_elements_activated_badmatch_materialization(
        &mut self,
        generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
        value: ModuleValue,
        plan: PreparedTermBuildPlan,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::get_map_elements_activated(generation, owner, value),
            plan,
            ResidentExceptionInstallMetadata::opcode_badmatch(),
        )
    }

    pub(crate) fn request_map_query_bif_badkey_materialization(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Result<InterpError, GetMapElementsSettlementFailure> {
        let (operation, owner, loci) = {
            let holder = self
                .resident_get_map_elements
                .as_deref()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            let ResidentMapQueryKind::Bif { operation, .. } = holder.kind else {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            };
            if holder.generation != generation
                || !matches!(
                    operation,
                    ResidentMapQueryBifOperation::ErlangMapGet
                        | ResidentMapQueryBifOperation::MapsGet
                )
                || holder.keys.len() != 1
                || holder.default.is_some()
            {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            (
                operation,
                holder.owner.shared_dispatch_borrow(),
                [holder.keys[0], holder.source],
            )
        };
        let mut resident_roles = Vec::new();
        resident_roles
            .try_reserve_exact(loci.len())
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        let mut activated_values = Vec::new();
        activated_values
            .try_reserve_exact(loci.len())
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        for locus in loci {
            match locus {
                ResidentMapUpdateOperandLocus::Resident(role) => {
                    let holder = self
                        .resident_get_map_elements
                        .as_deref()
                        .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                    if holder.category_word(role).is_none() {
                        return Err(GetMapElementsSettlementFailure::RootInventory);
                    }
                    if !resident_roles.contains(&role) {
                        resident_roles.push(role);
                    }
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let value = self
                        .resident_get_map_elements
                        .as_deref()
                        .and_then(|holder| holder.activated_values.get(ordinal))
                        .copied()
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    if !activated_values.contains(&value) {
                        activated_values.push(value);
                    }
                }
            }
        }
        let resident_count = resident_roles.len();
        let mut argument_roots = [0_usize; 2];
        for (argument, locus) in loci.into_iter().enumerate() {
            argument_roots[argument] = match locus {
                ResidentMapUpdateOperandLocus::Resident(role) => resident_roles
                    .iter()
                    .position(|candidate| *candidate == role)
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?,
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let value = self
                        .resident_get_map_elements
                        .as_deref()
                        .and_then(|holder| holder.activated_values.get(ordinal))
                        .copied()
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    resident_count
                        .checked_add(
                            activated_values
                                .iter()
                                .position(|candidate| *candidate == value)
                                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?,
                        )
                        .ok_or(GetMapElementsSettlementFailure::Allocation)?
                }
            };
        }
        let root_count = resident_count
            .checked_add(activated_values.len())
            .ok_or(GetMapElementsSettlementFailure::Allocation)?;
        let (module, function) = operation.mfa();
        let format_module = operation.error_format_module();
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let key = builder.existing(
                roots
                    .get(argument_roots[0])
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let map = builder.existing(
                roots
                    .get(argument_roots[1])
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut args = builder.nil()?;
            args = builder.cons(map, args)?;
            args = builder.cons(key, args)?;
            let tag = builder.atom(Atom::known("badkey"))?;
            let reason = builder.tuple(&[tag, key])?;
            let module = builder.atom(
                Atom::from_utf8(module.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let function = builder.atom(
                Atom::from_utf8(function.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let error_info_key = builder.atom(Atom::known("module"))?;
            let error_info_value = builder.atom(
                Atom::from_utf8(format_module.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let error_info = builder.singleton_map(error_info_key, error_info_value)?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|rejection| match rejection {
            RegionSetTermBuildRejection::Allocation => GetMapElementsSettlementFailure::Allocation,
            _ => GetMapElementsSettlementFailure::StaleRequest,
        })?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::map_query_bif(
                generation,
                owner,
                resident_roles.into_boxed_slice(),
                activated_values.into_boxed_slice(),
            ),
            plan,
            ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(19),
        )
        .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)
    }

    pub(crate) fn prepare_get_map_elements_badmatch_plan()
    -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let source = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tag = builder.atom(Atom::known("badmatch"))?;
            let reason = builder.tuple(&[tag, source])?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
    }

    pub(crate) fn request_native_record_field_error_materialization(
        &mut self,
        module: Atom,
        name: Atom,
        field: Atom,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let module = builder.atom(module)?;
            let name = builder.atom(name)?;
            let identity = builder.tuple(&[module, name])?;
            let field = builder.atom(field)?;
            let value = builder.tuple(&[identity, field])?;
            let tag = builder.atom(Atom::known("badfield"))?;
            let reason = builder.tuple(&[tag, value])?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(0),
            plan,
            ResidentExceptionInstallMetadata::fresh_reason(dreamvm_error::Class::Error),
        )
    }

    pub(crate) fn request_bif_badarg_materialization(
        &mut self,
        module: &'static str,
        function: &'static str,
        arity: usize,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        self.request_bif_atom_materialization("badarg", 3, module, function, arity)
    }

    pub(crate) fn request_bif_badopt_materialization(
        &mut self,
        module: &'static str,
        function: &'static str,
        arity: usize,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        self.request_bif_badarg_cause_materialization(module, function, arity, "badopt")
    }

    pub(crate) fn request_bif_session_materialization(
        &mut self,
        module: &'static str,
        function: &'static str,
        arity: usize,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        self.request_bif_badarg_cause_materialization(module, function, arity, "session")
    }

    pub(crate) fn request_bif_badarg_cause_materialization(
        &mut self,
        module: &'static str,
        function: &'static str,
        arity: usize,
        cause: &'static str,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        if arity > self.x_regs.len() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        let format_module = bif_format_module(module).unwrap_or("erl_erts_errors");
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                args = builder.cons(value, args)?;
            }
            let reason = builder.atom(Atom::known("badarg"))?;
            let module = builder.atom(
                Atom::from_utf8(module.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let function = builder.atom(
                Atom::from_utf8(function.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let cause = builder.atom(Atom::known(cause))?;
            let error_module = builder.atom(Atom::known(format_module))?;
            let error_info = builder.ordered_atom_map(&[
                (Atom::known("cause"), cause),
                (Atom::known("module"), error_module),
            ])?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(arity),
            plan,
            ResidentExceptionInstallMetadata::bif_badopt_with_synthetic_frame(),
        )
    }

    pub(crate) fn request_bif_atom_materialization(
        &mut self,
        reason: &'static str,
        reason_code: u8,
        module: &'static str,
        function: &'static str,
        arity: usize,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        if arity > self.x_regs.len() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        let format_module = bif_format_module(module).unwrap_or("erl_erts_errors");
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                args = builder.cons(value, args)?;
            }
            let reason = builder.atom(Atom::known(reason))?;
            let module = builder.atom(
                Atom::from_utf8(module.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let function = builder.atom(
                Atom::from_utf8(function.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let error_info_key = builder.atom(Atom::known("module"))?;
            let error_info_value = builder.atom(Atom::known(format_module))?;
            let error_info = builder.singleton_map(error_info_key, error_info_value)?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(arity),
            plan,
            ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(reason_code),
        )
    }

    /// Materialize the `erlang:apply/3` frame raised by an `apply` opcode whose
    /// dynamic module or function operand is not an atom.
    ///
    /// OTP's `fixed_apply` rewrites the logical BIF arguments to
    /// `{X[arity], X[arity + 1], X[0..arity]}` before calling `handle_error`
    /// with the `erlang:apply/3` MFA. Keep the register file immutable here and
    /// express that reorder solely in the destination-owned build plan, so a
    /// root-inventory retry observes the exact original instruction inputs.
    pub(crate) fn request_apply_badarg_materialization(
        &mut self,
        arity: usize,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        let root_count = arity
            .checked_add(2)
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if root_count > self.x_regs.len() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let module_argument = builder.existing(
                roots
                    .get(arity)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let function_argument = builder.existing(
                roots
                    .get(arity + 1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut arguments = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                arguments = builder.cons(value, arguments)?;
            }
            let mut apply_arguments = builder.nil()?;
            apply_arguments = builder.cons(arguments, apply_arguments)?;
            apply_arguments = builder.cons(function_argument, apply_arguments)?;
            apply_arguments = builder.cons(module_argument, apply_arguments)?;
            let reason = builder.atom(Atom::known("badarg"))?;
            let module = builder.atom(Atom::known("erlang"))?;
            let function = builder.atom(Atom::known("apply"))?;
            let error_info_key = builder.atom(Atom::known("module"))?;
            let error_info_value = builder.atom(Atom::known("erl_erts_errors"))?;
            let error_info = builder.singleton_map(error_info_key, error_info_value)?;
            let roles = builder.tuple(&[reason, module, function, apply_arguments, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(root_count),
            plan,
            ResidentExceptionInstallMetadata::bif_badarg_with_synthetic_frame(),
        )
    }

    pub(crate) fn request_function_clause_materialization(
        &mut self,
        arity: usize,
    ) -> Result<InterpError, ResidentExceptionMaterializationFailure> {
        if arity > self.x_regs.len() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        let plan = PreparedTermBuildPlan::build(arity, |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let value = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                args = builder.cons(value, args)?;
            }
            let reason = builder.atom(Atom::known("function_clause"))?;
            let roles = builder.tuple(&[reason, args])?;
            builder.select_result(roles)
        })
        .map_err(|_| ResidentExceptionMaterializationFailure::BuildPlan)?;
        self.request_resident_exception_materialization(
            ResidentExceptionRootSelection::x_prefix(arity),
            plan,
            ResidentExceptionInstallMetadata::function_clause_with_top_frame_args(),
        )
    }

    fn validate_map_update_exception_holder(
        &self,
        generation: core::num::NonZeroU64,
        failure: ResidentMapUpdateExceptionKind,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        let holder = self
            .resident_map_update
            .as_deref()
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if holder.generation != generation
            || holder.resume_ip != self.ip
            || holder.fail != Label::NO_FAIL
            || holder.fail_ip.is_some()
            || !holder.failure_is_clean()
            || holder.failure_locus(failure).is_err()
            || !self.prepared_operand_destination_matches(holder.destination, holder.dst)
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        let restored = holder
            .roots
            .get(holder.destination_root_ordinal)
            .copied()
            .ok_or(ResidentExceptionMaterializationFailure::RootInventory)?;
        let current = self
            .resident_process_word(holder.destination)
            .map_err(|_| ResidentExceptionMaterializationFailure::RootInventory)?;
        if current != restored {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    fn retire_map_update_exception_holder(
        &mut self,
        generation: core::num::NonZeroU64,
        failure: ResidentMapUpdateExceptionKind,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_map_update_exception_holder(generation, failure)?;
        let holder = self
            .resident_map_update
            .as_deref()
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        let destination = holder.dst;
        let restored = holder
            .roots
            .get(holder.destination_root_ordinal)
            .copied()
            .ok_or(ResidentExceptionMaterializationFailure::RootInventory)?;
        *self.prepared_operand_destination_slot(destination) = restored;
        self.resident_map_update = None;
        Ok(())
    }

    fn validate_get_map_elements_exception_holder(
        &self,
        generation: core::num::NonZeroU64,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        let holder = self
            .resident_get_map_elements
            .as_deref()
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if holder.generation != generation
            || holder.resume_ip != self.ip
            || holder.fail != Label::NO_FAIL
            || holder.fail_ip.is_some()
            || !holder.missing
            || holder.selection.is_some()
            || holder.result_initialized
            || holder.result_complete
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || holder.destinations.iter().any(|(register, prepared)| {
                !self.prepared_operand_destination_matches(*register, *prepared)
            })
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    fn validate_resident_exception_materialization(
        &self,
        request: &ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        let pending = self
            .cold
            .pending_resident_exception_materialization
            .as_ref()
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if pending.generation != request.generation
            || pending.resume_ip != request.resume_ip
            || pending.retry_writable_initialization != request.retry_writable_initialization
            || self.exception.is_some()
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        if pending.retire_map_update.is_some() != pending.map_update_failure.is_some() {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        if let Some(generation) = pending.retire_get_map_elements {
            self.validate_get_map_elements_exception_holder(generation)?;
        }
        if let (Some(generation), Some(failure)) =
            (pending.retire_map_update, pending.map_update_failure)
        {
            self.validate_map_update_exception_holder(generation, failure)?;
        }
        Ok(())
    }

    /// Validate one exception request before its heap transaction begins.
    #[doc(hidden)]
    pub fn prepare_resident_exception_materialization(
        &self,
        request: &ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(request)
    }

    /// Retire one exact unpublished exception request after precommit failure.
    #[doc(hidden)]
    pub fn abort_resident_exception_materialization(
        &mut self,
        request: ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(&request)?;
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_materialization.take())
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if let Some(generation) = pending.retire_get_map_elements {
            self.validate_get_map_elements_exception_holder(generation)?;
            self.resident_get_map_elements
                .take()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        }
        if let (Some(generation), Some(failure)) =
            (pending.retire_map_update, pending.map_update_failure)
        {
            self.retire_map_update_exception_holder(generation, failure)?;
        }
        if let Some(generation) = pending.retire_writable_construction
            && self
                .resident_writable_construction
                .as_ref()
                .is_some_and(|holder| holder.generation == generation)
        {
            let holder = self
                .resident_writable_construction
                .as_ref()
                .expect("the validated writable exception holder remains present");
            let destination = holder.dst;
            let restored = holder
                .roots
                .get(holder.destination_root_ordinal)
                .copied()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
            *self.prepared_operand_destination_slot(destination) = restored;
            self.resident_writable_construction = None;
        }
        Ok(())
    }

    /// Withdraw one retryable map-query exception request without retiring it.
    ///
    /// Only the exception plan and its pending generation are discarded. The
    /// The exact missing source and already published GetMapElements prefix
    /// remain in the holder, so retry cannot replay membership work.
    #[doc(hidden)]
    pub fn retry_get_map_elements_exception_materialization(
        &mut self,
        request: ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(&request)?;
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_materialization.take())
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        let generation = pending
            .retire_get_map_elements
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if pending.retire_map_update.is_some()
            || pending.map_update_failure.is_some()
            || pending.retire_writable_construction.is_some()
            || pending.retry_writable_initialization
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        self.validate_get_map_elements_exception_holder(generation)
    }

    /// Withdraw one retryable map-update exception request without retiring it.
    #[doc(hidden)]
    pub fn retry_map_update_exception_materialization(
        &mut self,
        request: ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(&request)?;
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_materialization.take())
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        let (generation, failure) = pending
            .retire_map_update
            .zip(pending.map_update_failure)
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if pending.retire_get_map_elements.is_some()
            || pending.retire_writable_construction.is_some()
            || pending.retry_writable_initialization
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        self.validate_map_update_exception_holder(generation, failure)
    }

    /// Withdraw one retryable writable exception request without retiring it.
    ///
    /// The request's semantic plan was consumed by the rejected heap attempt,
    /// but the durable writable failure still owns every input required to
    /// rebuild that plan. Clearing only this pending generation lets the
    /// scheduler retry exception construction without replaying phase one or
    /// any ordered put.
    #[doc(hidden)]
    pub fn retry_writable_exception_materialization(
        &mut self,
        request: ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(&request)?;
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_materialization.take())
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        let generation = pending
            .retire_writable_construction
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        let holder = self
            .resident_writable_construction
            .as_ref()
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if holder.generation != generation
            || !matches!(
                holder.stage,
                ResidentWritableConstructionStage::PreAppendFailure { .. }
                    | ResidentWritableConstructionStage::PostAppendFailure { .. }
            )
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    /// Withdraw one retryable BsInit system-limit exception request.
    ///
    /// No writable accumulator exists on this path. Clearing only the exact
    /// pending exception generation leaves the rootless initialization
    /// request eligible to rebuild the same `system_limit` exception without
    /// changing X0 or the instruction pointer.
    #[doc(hidden)]
    pub fn retry_writable_initialization_exception_materialization(
        &mut self,
        request: ResidentExceptionMaterializationRequest,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(&request)?;
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_materialization.take())
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if !pending.retry_writable_initialization
            || pending.retire_get_map_elements.is_some()
            || pending.retire_map_update.is_some()
            || pending.map_update_failure.is_some()
            || pending.retire_writable_construction.is_some()
        {
            return Err(ResidentExceptionMaterializationFailure::StaleRequest);
        }
        Ok(())
    }

    /// Publish one completely installed resident exception after heap commit.
    #[doc(hidden)]
    pub fn finish_resident_exception_materialization(
        &mut self,
        request: ResidentExceptionMaterializationRequest,
        exception: ResidentException,
    ) -> Result<(), ResidentExceptionMaterializationFailure> {
        self.validate_resident_exception_materialization(&request)?;
        let pending = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_materialization.take())
            .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        if let Some(generation) = pending.retire_get_map_elements {
            self.validate_get_map_elements_exception_holder(generation)?;
            self.resident_get_map_elements
                .take()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
        }
        if let (Some(generation), Some(failure)) =
            (pending.retire_map_update, pending.map_update_failure)
        {
            self.retire_map_update_exception_holder(generation, failure)?;
        }
        if let Some(generation) = pending.retire_writable_construction
            && self
                .resident_writable_construction
                .as_ref()
                .is_some_and(|holder| holder.generation == generation)
        {
            let holder = self
                .resident_writable_construction
                .as_ref()
                .expect("the validated writable exception holder remains present");
            let destination = holder.dst;
            let restored = holder
                .roots
                .get(holder.destination_root_ordinal)
                .copied()
                .ok_or(ResidentExceptionMaterializationFailure::StaleRequest)?;
            *self.prepared_operand_destination_slot(destination) = restored;
            self.resident_writable_construction = None;
        }
        self.install_resident_exception(exception);
        Ok(())
    }

    pub(crate) fn resident_stacktrace_frames(
        &self,
        current: &ExecutionModuleDispatchBorrow,
        omit_raise_site: bool,
        cap: usize,
    ) -> Result<Vec<ResidentStacktraceFrame>, ResidentExceptionUnwindFailure> {
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(cap)
            .map_err(|_| ResidentExceptionUnwindFailure::BuildPlan)?;
        let append = |frames: &mut Vec<ResidentStacktraceFrame>,
                      module: &ExecutionModuleDispatchBorrow,
                      function_ip: usize,
                      line_ip: usize| {
            if frames.len() >= cap {
                return;
            }
            let Some(function) = module.function_at_ip(function_ip) else {
                return;
            };
            let location = module.location_at_ip(line_ip);
            frames.push(ResidentStacktraceFrame {
                module: module.atom(module.name).atom().clone(),
                function: module.atom(function.name).atom().clone(),
                arity: i64::from(function.arity),
                file: location.as_ref().map(|location| location.file.to_string()),
                line: location.map_or(0, |location| location.line),
            });
        };
        // Builtin catalog coordinates are not BEAM callers. The exact native
        // entry intercept also admits OTP's exported apply instruction wrappers;
        // those retain their genuine wrapper frame behind any BIF error prefix.
        let instruction_wrapper = current.is_native_process_entry()
            && current.function_at_ip(self.ip).is_some_and(|function| {
                matches!(
                    native_entry_intercept_kind(
                        current.atom(current.name).atom().as_str(),
                        current.atom(function.name).atom().as_str(),
                        function.arity,
                    ),
                    Some(NativeEntryInterceptKind::Apply2 | NativeEntryInterceptKind::Apply3)
                )
            });
        if !omit_raise_site && (!current.is_native_process_entry() || instruction_wrapper) {
            append(&mut frames, current, self.ip, self.ip);
        }
        let mut active_module: Option<ExecutionModuleDispatchBorrow> = None;
        // Resolve return-frame owners only while the requested prefix has room.
        if frames.len() < cap {
            for return_frame in self.call_stack.iter().rev() {
                if frames.len() >= cap {
                    break;
                }
                if return_frame
                    .return_attachment
                    .as_ref()
                    .and_then(|attachment| attachment.trace.as_ref())
                    .is_some_and(|mark| mark.native_origin.is_some())
                {
                    continue;
                }

                let module = match return_frame.return_module.as_ref() {
                    Some(owner) => {
                        active_module = Some(owner.dispatch_borrow());
                        active_module
                            .as_ref()
                            .expect("a return owner was installed")
                    }
                    None => active_module.as_ref().unwrap_or(current),
                };
                append(
                    &mut frames,
                    module,
                    return_frame.return_ip,
                    return_frame.return_ip.saturating_sub(1),
                );
            }
        }
        normalize_captured_boot_tail(
            &mut frames,
            cap,
            |frame, module, function, arity| {
                frame.module.as_str() == module
                    && frame.function.as_str() == function
                    && frame.arity == arity
            },
            |function, arity| ResidentStacktraceFrame {
                module: Atom::known("init"),
                function: Atom::known(function),
                arity,
                file: None,
                line: 0,
            },
        );
        Ok(frames)
    }

    /// Reserve one caught exception unwind without mutating live execution.
    #[doc(hidden)]
    pub(crate) fn request_resident_exception_unwind(
        &mut self,
        current: &ExecutionModuleDispatchBorrow,
        current_owner: &ExecutionModuleOwner,
    ) -> Result<ResidentExceptionUnwindRequest, ResidentExceptionUnwindFailure> {
        if self.cold.pending_resident_exception_unwind.is_some() {
            return Err(ResidentExceptionUnwindFailure::StaleRequest);
        }
        let exception = self
            .exception
            .as_ref()
            .ok_or(ResidentExceptionUnwindFailure::StaleRequest)?;
        let catch_frame = (!exception.is_panic())
            .then(|| self.catch_stack.last().cloned())
            .flatten();
        let (target, trace_start, builds_catch_value, pending_handler_ip) =
            if let Some(frame) = catch_frame {
                let target_call_depth = frame.stack_depth as usize;

                let handler_owner = self
                    .module_catch_stack
                    .last()
                    .filter(|handler| !handler.same_owner(current_owner))
                    .map(ExecutionModuleCatchContinuation::execution_owner);
                let handler_module = handler_owner
                    .as_ref()
                    .map(ExecutionModuleOwner::module)
                    .unwrap_or(current);
                let handler_ip = resolve_label(handler_module, Label(frame.label))
                    .map_err(|_| ResidentExceptionUnwindFailure::BuildPlan)?;
                let builds_catch_value =
                    resident_catch_handler_builds_value(&handler_module.instructions, handler_ip)
                        .ok_or(ResidentExceptionUnwindFailure::BuildPlan)?;
                (
                    ResidentExceptionUnwindTarget::Caught {
                        handler_ip,
                        handler_owner,
                        target_call_depth,
                        target_y_depth: frame.y_stack_depth as usize,
                        target_stack_words: frame.stack_words as usize,
                    },
                    target_call_depth,
                    builds_catch_value,
                    Some(handler_ip),
                )
            } else {
                (ResidentExceptionUnwindTarget::Uncaught, 0, false, None)
            };
        if let ResidentExceptionUnwindTarget::Caught { target_y_depth, .. } = &target
            && (self.x_regs.len() < 4 || self.y_stack.len() < *target_y_depth)
        {
            return Err(ResidentExceptionUnwindFailure::BuildPlan);
        }
        let uncaught = matches!(&target, ResidentExceptionUnwindTarget::Uncaught);
        let trace_mark_count = self.call_stack[trace_start..]
            .iter()
            .filter_map(|frame| {
                frame
                    .return_attachment
                    .as_ref()
                    .and_then(|attachment| attachment.trace.as_ref())
            })
            .flat_map(|mark| mark.routes.iter())
            .filter(|route| route.exception && route.mark.is_some())
            .count();
        let mut exception_trace_marks = Vec::new();
        exception_trace_marks
            .try_reserve_exact(trace_mark_count)
            .map_err(|_| ResidentExceptionUnwindFailure::BuildPlan)?;
        if trace_mark_count != 0 && exception_trace_marks.capacity() != trace_mark_count {
            return Err(ResidentExceptionUnwindFailure::BuildPlan);
        }
        let root_count = exception.term_root_count();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(root_count)
            .map_err(|_| ResidentExceptionUnwindFailure::BuildPlan)?;
        if root_count != 0 && roles.capacity() != root_count {
            return Err(ResidentExceptionUnwindFailure::BuildPlan);
        }
        roles.extend(exception.term_roles());
        if roles.len() != root_count {
            return Err(ResidentExceptionUnwindFailure::BuildPlan);
        }
        let role_index = |role| roles.iter().position(|candidate| *candidate == role);
        let reason_role = role_index(OwnedExceptionTermRole::Value)
            .ok_or(ResidentExceptionUnwindFailure::BuildPlan)?;
        let provided_role = role_index(OwnedExceptionTermRole::ProvidedStacktrace);
        let captured_role = role_index(OwnedExceptionTermRole::CapturedStack);
        let prebuilt_role = role_index(OwnedExceptionTermRole::PrebuiltTopFrame);
        let synthetic_module_role = role_index(OwnedExceptionTermRole::SyntheticModule);
        let synthetic_function_role = role_index(OwnedExceptionTermRole::SyntheticFunction);
        let synthetic_args_role = role_index(OwnedExceptionTermRole::SyntheticArgsOrArity);
        let top_args_role = role_index(OwnedExceptionTermRole::TopFrameArgs);
        let error_info_role = role_index(OwnedExceptionTermRole::TopFrameErrorInfo);
        let class = exception.class();
        let flags = exception.flags();
        let cap = dreamvm_bif_erlang::vm_registries::spawn_defaults_snapshot()
            .backtrace_depth
            .max(1);
        let frames = if provided_role.is_some() || captured_role.is_some() {
            Vec::new()
        } else {
            self.resident_stacktrace_frames(
                current,
                exception.omit_raise_site_frame(),
                cap.saturating_sub(usize::from(
                    prebuilt_role.is_some()
                        || (synthetic_module_role.is_some()
                            && synthetic_function_role.is_some()
                            && synthetic_args_role.is_some()),
                )),
            )?
        };
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            macro_rules! existing {
                ($ordinal:expr) => {
                    builder.existing(
                        roots
                            .get($ordinal)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?
                };
            }
            let reason = existing!(reason_role);
            let stacktrace = if let Some(role) = provided_role.or(captured_role) {
                existing!(role)
            } else {
                let error_info_extra = if let Some(role) = error_info_role {
                    let error_info = existing!(role);
                    let key = builder.atom(Atom::known("error_info"))?;
                    let row = builder.tuple(&[key, error_info])?;
                    let nil = builder.nil()?;
                    Some(builder.cons(row, nil)?)
                } else {
                    None
                };
                let has_prebuilt = prebuilt_role.is_some();
                let has_synthetic = synthetic_module_role.is_some()
                    && synthetic_function_role.is_some()
                    && synthetic_args_role.is_some();
                let prefix_len = usize::from(has_prebuilt || has_synthetic);
                let frame_count = frames.len().min(cap.saturating_sub(prefix_len));
                let mut list = builder.nil()?;
                for ordinal in (0..frame_count).rev() {
                    let frame = &frames[ordinal];
                    let module = builder.atom(frame.module.clone())?;
                    let function = builder.atom(frame.function.clone())?;
                    let arity_or_args = if ordinal == 0
                        && synthetic_module_role.is_none()
                        && let Some(role) = top_args_role
                    {
                        existing!(role)
                    } else {
                        builder.small(frame.arity)?
                    };
                    let mut location = if ordinal == 0 && synthetic_module_role.is_none() {
                        match error_info_extra {
                            Some(location) => location,
                            None => builder.nil()?,
                        }
                    } else {
                        builder.nil()?
                    };
                    if let Some(file) = frame.file.as_ref() {
                        let line_key = builder.atom(Atom::known("line"))?;
                        let line = builder.small(i64::from(frame.line))?;
                        let line_row = builder.tuple(&[line_key, line])?;
                        location = builder.cons(line_row, location)?;
                        let mut file_value = builder.nil()?;
                        for character in file.chars().rev() {
                            let character = builder.small(i64::from(u32::from(character)))?;
                            file_value = builder.cons(character, file_value)?;
                        }
                        let file_key = builder.atom(Atom::known("file"))?;
                        let file_row = builder.tuple(&[file_key, file_value])?;
                        location = builder.cons(file_row, location)?;
                    }
                    let frame = builder.tuple(&[module, function, arity_or_args, location])?;
                    list = builder.cons(frame, list)?;
                }
                if let Some(role) = prebuilt_role {
                    let frame = existing!(role);
                    list = builder.cons(frame, list)?;
                } else if let (Some(module), Some(function), Some(args)) = (
                    synthetic_module_role,
                    synthetic_function_role,
                    synthetic_args_role,
                ) {
                    let module = existing!(module);
                    let function = existing!(function);
                    let args = existing!(args);
                    let location = match error_info_extra {
                        Some(location) => location,
                        None => builder.nil()?,
                    };
                    let frame = builder.tuple(&[module, function, args, location])?;
                    list = builder.cons(frame, list)?;
                }
                list
            };
            let class_value = builder.atom(
                Atom::from_utf8(class.as_str().as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let terminal_value = if uncaught {
                match class {
                    dreamvm_error::Class::Error => builder.tuple(&[reason, stacktrace])?,
                    dreamvm_error::Class::Throw => {
                        let nocatch = builder.atom(Atom::known("nocatch"))?;
                        let promoted = builder.tuple(&[nocatch, reason])?;
                        builder.tuple(&[promoted, stacktrace])?
                    }
                    dreamvm_error::Class::Exit => reason,
                }
            } else if builds_catch_value {
                match class {
                    dreamvm_error::Class::Throw => reason,
                    dreamvm_error::Class::Exit => {
                        let exit = builder.atom(Atom::known("EXIT"))?;
                        builder.tuple(&[exit, reason])?
                    }
                    dreamvm_error::Class::Error => {
                        let inner = builder.tuple(&[reason, stacktrace])?;
                        let exit = builder.atom(Atom::known("EXIT"))?;
                        builder.tuple(&[exit, inner])?
                    }
                }
            } else {
                builder.nil()?
            };
            let outputs = builder.tuple(&[reason, stacktrace, class_value, terminal_value])?;
            builder.select_result(outputs)
        })
        .map_err(|_| ResidentExceptionUnwindFailure::BuildPlan)?;
        let generation = self
            .cold
            .next_resident_exception_unwind_generation
            .ok_or(ResidentExceptionUnwindFailure::GenerationExhausted)?;
        let cold = self
            .cold
            .try_ensure_mut()
            .ok_or(ResidentExceptionUnwindFailure::BuildPlan)?;
        cold.next_resident_exception_unwind_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        // Every fallible census, stacktrace, and build-plan decision is now
        // complete. Move the pre-armed provider marks from the frames this
        // unwind will retire into the already exact-capacity request storage.
        // A later scheduler retry therefore owns the marks without cloning or
        // reconstructing their generation, route, MFA, or timestamp.
        for frame_index in (trace_start..self.call_stack.len()).rev() {
            let frame = &mut self.call_stack[frame_index];
            if let Some(mark) = frame
                .return_attachment
                .as_mut()
                .and_then(|attachment| attachment.trace.as_mut())
            {
                for (route_index, route) in mark.routes.iter_mut().enumerate().rev() {
                    if route.exception
                        && let Some(mark) = route.mark.take()
                    {
                        exception_trace_marks.push(ResidentExceptionFromMark {
                            frame_index,
                            route_index,
                            mark,
                        });
                    }
                }
            }
        }
        debug_assert_eq!(exception_trace_marks.len(), trace_mark_count);
        self.cold
            .as_mut_opt()
            .expect("admitted cold unwind slot")
            .pending_resident_exception_unwind = Some(PendingResidentExceptionUnwind {
            generation,
            resume_ip: self.ip,
            handler_ip: pending_handler_ip,
        });
        Ok(ResidentExceptionUnwindRequest {
            generation,
            resume_ip: self.ip,
            exception_root_count: root_count,
            class,
            flags,
            target,
            exception_trace_start: trace_start,
            exception_trace_mark_count: trace_mark_count,
            exception_trace_marks,
            plan: Some(plan),
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn validate_resident_exception_unwind(
        &self,
        request: &ResidentExceptionUnwindRequest,
    ) -> Result<(), ResidentExceptionUnwindFailure> {
        let pending = self
            .cold
            .pending_resident_exception_unwind
            .as_ref()
            .ok_or(ResidentExceptionUnwindFailure::StaleRequest)?;
        let handler_ip = match &request.target {
            ResidentExceptionUnwindTarget::Caught { handler_ip, .. } => Some(*handler_ip),
            ResidentExceptionUnwindTarget::Uncaught => None,
        };
        if pending.generation != request.generation
            || pending.resume_ip != request.resume_ip
            || pending.handler_ip != handler_ip
            || self.exception.is_none()
        {
            return Err(ResidentExceptionUnwindFailure::StaleRequest);
        }
        Ok(())
    }

    /// Validate one unwind request before its heap transaction begins.
    #[doc(hidden)]
    pub fn prepare_resident_exception_unwind(
        &self,
        request: &ResidentExceptionUnwindRequest,
    ) -> Result<(), ResidentExceptionUnwindFailure> {
        self.validate_resident_exception_unwind(request)
    }

    /// Retire one exact unpublished unwind request after precommit failure.
    #[doc(hidden)]
    pub fn abort_resident_exception_unwind(
        &mut self,
        request: ResidentExceptionUnwindRequest,
    ) -> Result<(), ResidentExceptionUnwindFailure> {
        self.validate_resident_exception_unwind(&request)?;
        if request.exception_trace_marks.len() != request.exception_trace_mark_count
            || request.exception_trace_marks.iter().any(|pending| {
                pending.frame_index < request.exception_trace_start
                    || self
                        .call_stack
                        .get(pending.frame_index)
                        .and_then(|frame| {
                            frame
                                .return_attachment
                                .as_ref()
                                .and_then(|attachment| attachment.trace.as_ref())
                        })
                        .and_then(|mark| mark.routes.get(pending.route_index))
                        .is_none_or(|route| !route.exception || route.mark.is_some())
            })
        {
            return Err(ResidentExceptionUnwindFailure::StaleRequest);
        }
        for pending in request.exception_trace_marks {
            self.call_stack[pending.frame_index]
                .return_attachment
                .as_mut()
                .and_then(|attachment| attachment.trace.as_mut())
                .expect("a validated exception mark retains its exact frame")
                .routes[pending.route_index]
                .mark = Some(pending.mark);
        }
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_unwind.take())
            .expect("a validated unwind request retains its private holder");
        Ok(())
    }

    /// Publish one caught or heap-independent uncaught exception terminal.
    #[doc(hidden)]
    pub fn finish_resident_exception_unwind(
        &mut self,
        request: ResidentExceptionUnwindRequest,
        outputs: [ProcessWord; 4],
        non_value: ProcessWord,
        terminal_terms: Option<dreamvm_term::OwnedTermCohort>,
        caught_exception_value: Option<OwnedTerm>,
        allocated_words: u64,
    ) -> Result<ResidentExceptionUnwindDisposition, ResidentExceptionUnwindFailure> {
        self.validate_resident_exception_unwind(&request)?;
        let uncaught = request.is_uncaught();
        let has_exception_from = request.has_exception_from_marks();
        if uncaught != terminal_terms.is_some()
            || (uncaught && caught_exception_value.is_some())
            || (!uncaught && has_exception_from != caught_exception_value.is_some())
            || request.exception_trace_marks.len() != request.exception_trace_mark_count
        {
            return Err(ResidentExceptionUnwindFailure::ResultProjection);
        }
        if terminal_terms
            .as_ref()
            .is_some_and(|terminal_terms| terminal_terms.len() != 3)
        {
            return Err(ResidentExceptionUnwindFailure::ResultProjection);
        }
        let (crossed_frames, crossed_depth) = match &request.target {
            ResidentExceptionUnwindTarget::Uncaught => (self.call_stack.as_slice(), 0),
            ResidentExceptionUnwindTarget::Caught {
                target_call_depth, ..
            } => (
                self.call_stack
                    .get(*target_call_depth..)
                    .ok_or(ResidentExceptionUnwindFailure::StaleRequest)?,
                *target_call_depth,
            ),
        };
        let crossed_ets_folds = crossed_frames
            .iter()
            .filter(|frame| frame.resident_ets_fold().is_some())
            .count();
        if crossed_ets_folds > self.cold.parked_resident_ets_folds.len()
            || crossed_frames
                .iter()
                .enumerate()
                .filter_map(|(offset, frame)| {
                    frame
                        .resident_ets_fold()
                        .map(|sentinel| (sentinel, crossed_depth + offset))
                })
                .rev()
                .zip(self.cold.parked_resident_ets_folds.iter().rev())
                .any(|((sentinel, depth), holder)| {
                    sentinel.call_depth != depth
                        || sentinel.generation != holder.generation
                        || !matches!(*holder.stage, ResidentEtsStage::FoldCallback { .. })
                })
            || (uncaught && crossed_ets_folds != self.cold.parked_resident_ets_folds.len())
        {
            return Err(ResidentExceptionUnwindFailure::StaleRequest);
        }
        // The checks above are the last fallible part of this terminal. From
        // here onward the request and exception holders are consumed once,
        // and caught registers or the uncaught owner are published without a
        // typed failure edge that could strand already committed state.
        // This actual terminal supersedes the admitted callee before any
        // handler register/IP publication. Unfinished entry hooks must not run.
        *self.gates.admitted_beam_call_entry_mut() = None;
        self.gates.clear_paid_call_source();
        if self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .is_some_and(|holder| holder.prebody_request.is_some())
        {
            self.clear_resident_stateless_bif();
        }
        if self
            .cold
            .parked_direct_process_bif_trap
            .as_ref()
            .is_some_and(|holder| {
                matches!(
                    holder.stage,
                    ParkedResidentProcessBifTrapStage::BeforeBody
                        | ParkedResidentProcessBifTrapStage::Declined
                )
            })
            && let Some(cold) = self.cold.as_mut_opt()
        {
            cold.parked_direct_process_bif_trap = None;
        }
        self.gates.expire_debugger_x_context();
        if self.call_stack[crossed_depth..].iter().any(|frame| {
            frame
                .return_attachment
                .as_ref()
                .and_then(|attachment| attachment.trace.as_ref())
                .is_some_and(|mark| !mark.profile_returns.is_empty())
        }) {
            let vm = dreamvm_bif_erlang::vm_registries::current_vm()
                .expect("profiled exception commit retains its exact running VM");
            for frame in self.call_stack[crossed_depth..].iter_mut().rev() {
                if let Some(mark) = frame
                    .return_attachment
                    .as_mut()
                    .and_then(|attachment| attachment.trace.as_mut())
                {
                    dreamvm_bif_erlang::trace::restore_selected_call_profiles(
                        &vm,
                        &self.pid,
                        &mut mark.profile_returns,
                        allocated_words,
                    );
                }
            }
        }
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_resident_exception_unwind.take())
            .expect("a validated unwind request retains its private holder");
        self.exception
            .take()
            .expect("a validated unwind request retains its installed exception");
        // A caught retry can revisit the same owner and IP. Its entry is a
        // new invocation, while crossed trace marks belong only to this unwind.
        *self.gates.selected_completed_call_trace_entry_mut() = None;
        // The caught registers below are a new execution frontier. A `live`
        // hint recorded by the abandoned instruction stream cannot describe
        // X0 through X3 after unwind, and retaining it can exclude the newly
        // published stacktrace from the next slot-boundary root scan.
        self.gc_live_hint = None;
        // The abandoned instruction cannot retain semantic roots or a
        // same-IP continuation across the exception's execution frontier.
        self.finish_resident_lexical_semantic();
        let retained_folds = self
            .cold
            .parked_resident_ets_folds
            .len()
            .checked_sub(crossed_ets_folds)
            .expect("crossed fold count was validated");
        self.cancel_ets_holders_from(retained_folds);
        let ResidentExceptionUnwindRequest {
            class,
            flags,
            target,
            exception_trace_marks,
            ..
        } = request;
        let exception_trace_marks = exception_trace_marks.into_boxed_slice();
        match target {
            ResidentExceptionUnwindTarget::Uncaught => {
                let terminal = ResidentExceptionUncaughtTerminal::new(
                    class,
                    flags,
                    terminal_terms
                        .expect("a validated uncaught result retains its terminal cohort"),
                    exception_trace_marks,
                );
                Ok(ResidentExceptionUnwindDisposition::Uncaught(terminal))
            }
            ResidentExceptionUnwindTarget::Caught {
                handler_ip,
                handler_owner,
                target_call_depth,
                target_y_depth,
                target_stack_words,
            } => {
                let exception_from =
                    caught_exception_value.map(|value| ResidentCaughtExceptionFromTerminal {
                        class,
                        value,
                        marks: exception_trace_marks,
                    });

                self.truncate_return_frames(target_call_depth);
                let retained_y_ceiling = self
                    .catch_stack
                    .iter()
                    .map(|frame| frame.y_stack_depth as usize)
                    .chain(self.call_stack.iter().map(|frame| {
                        frame.debugger_saved_x().map_or(frame.caller_y_top, |bank| {
                            frame.caller_y_top.max(bank.start + bank.live)
                        })
                    }))
                    .fold(target_y_depth, usize::max);
                if retained_y_ceiling < self.y_stack.len() {
                    self.scrub_abandoned_y_slots(retained_y_ceiling, self.y_stack.len());
                }
                self.y_top = target_y_depth;
                self.restore_stack_words(target_stack_words);
                assert!(self.y_stack.len() >= target_y_depth);
                assert!(self.x_regs.len() >= 4);
                self.x_regs[0] = non_value;
                self.x_regs[1] = outputs[0];
                self.x_regs[2] = outputs[1];
                self.x_regs[3] = outputs[2];
                self.caught_stacktrace = outputs[1];
                self.caught_catch_value = Some(outputs[3]);
                self.caught_class = class;
                self.caught_exception_pending = true;
                self.ip = handler_ip;
                if let Some(owner) = handler_owner {
                    self.dispatch_module = Some(owner);
                }
                Ok(ResidentExceptionUnwindDisposition::Caught(exception_from))
            }
        }
    }

    /// Number of roots in the opaque resident exception holder.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_exception_root_count(&self) -> usize {
        {
            self.exception
                .as_ref()
                .map_or(0, ResidentException::term_root_count)
        }
    }

    /// Whether the selected resident currently owns an in-flight exception.
    #[doc(hidden)]
    #[must_use]
    pub fn has_resident_exception(&self) -> bool {
        self.exception.is_some()
    }

    /// Clear the live exception after OTP's literal-area check found its
    /// value in a retiring Fragment. The semantic root inventory must be
    /// dropped before calling this method so its borrowed term slots end.
    #[doc(hidden)]
    pub fn clear_exception_after_literal_gc_need_check(&mut self) -> bool {
        self.exception.take().is_some()
    }

    /// Publish one atomically installed exception into the empty resident slot.
    #[doc(hidden)]
    pub fn install_resident_exception(&mut self, exception: ResidentException) {
        // A helper's returned receive cursor cannot authorize a handler's
        // terminal instruction. Ordinary selected receive seats retain their
        // existing exception and retirement behavior.
        if matches!(
            self.resident_receive_candidate,
            Some(ResidentReceiveCandidateHolder::Current)
        ) {
            self.resident_receive_candidate = None;
        }
        assert!(
            self.exception.is_none(),
            "resident exception publication cannot overwrite a live holder"
        );
        if let Some(cold) = self.cold.as_mut_opt() {
            cold.pending_dynamic_apply_outer.clear();
            cold.pending_dynamic_apply_ready_result = None;
        }
        self.pending_dynamic_apply_replay = false;
        self.exception = Some(exception);
    }
}

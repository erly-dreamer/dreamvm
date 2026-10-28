//! InterpError and its From impls.

use crate::*;

/// Errors produced by the interpreter.
#[derive(Debug, Error)]
#[allow(
    clippy::large_enum_variant,
    reason = "move-only settlement receipts remain inline without a new allocation failure"
)]
pub enum InterpError {
    /// Accepted local-call transition awaiting the actual scoped native consumer.
    #[error("accepted native local call entry requested")]
    NativeLocalCallEntryRequested(NativeLocalCallEntryRequest),
    /// Fresh transaction entry offered by the current Dispatcher after return.
    #[cfg(feature = "scoped-transaction-jit")]
    #[doc(hidden)]
    #[error("fresh native transaction entry requested")]
    NativeTransactionEntryRequested(NativeTransactionEntryRequest),
    /// The instruction pointer moved out of bounds.
    #[error("instruction pointer out of range: ip={ip} module={module}")]
    InstructionPointerOutOfRange {
        /// The out-of-range IP value.
        ip: usize,
        /// The module the dispatcher tried to fetch from. Names *which*
        /// module's instructions array the IP fell off the end of -- the
        /// difference between "the IP is past the end of erlang.beam"
        /// (probably real) and "the IP is past the end of a small caller
        /// module, but the IP is a valid IP in some other module" (a real
        /// bug: a popped Return frame's `(return_ip, return_module)`
        /// desync, where the popped IP is valid for the frame's pusher-
        /// module but the current `cur_module` is a different module the
        /// dispatcher then mis-indexes).
        module: String,
    },

    /// The interpreter encountered an opcode or sub-operation it does not
    /// implement.
    ///
    /// `opcode` is the BEAM genop number (1-191, sourced from OTP
    /// `lib/compiler/src/genop.tab`). Opcode 0 is a sentinel for
    /// interpreter-internal errors that are not tied to a specific BEAM opcode
    /// (dispatch edge-cases, runtime invariant violations).
    ///
    /// `name` disambiguates sub-operations within an opcode (e.g. separate
    /// bitstring alignment checks within `bs_match` opcode 182). Tests can
    /// pattern-match on `opcode` for precise opcode-level assertions and use
    /// `name` for sub-operation specifics.
    ///
    /// The v0.3 `String` form was free-form and required string grep in tests.
    /// The v0.4 `name: &'static str` form added machine-readable names but no
    /// numeric opcode. This structured form completes the transition.
    #[error("unsupported instruction: {name} (opcode {opcode})")]
    UnsupportedInstruction {
        /// BEAM genop number (OTP genop.tab, 1-191). 0 = interpreter-internal.
        opcode: u32,
        /// Sub-operation name within the opcode, or the opcode name itself.
        name: &'static str,
    },

    /// A selected source operand did not belong to the current activated
    /// generation's exact atom or literal image.
    #[doc(hidden)]
    #[error("selected operand carries a foreign activated image locus")]
    ForeignActivatedOperand,

    /// The selected process slot did not carry its sole lexical term lender.
    #[doc(hidden)]
    #[error("selected dispatch has no current-process lexical term lender")]
    MissingLexicalTermLender,

    /// The running Task has not materialized its cold semantic workspace yet.
    #[doc(hidden)]
    #[error("operand-local semantic workspace is not materialized at ip {resume_ip}")]
    LexicalSemanticWorkspaceRequested {
        /// Exact instruction pointer whose opcode has not been admitted yet.
        resume_ip: usize,
    },

    /// Exact resident or activated storage failed a scalar lexical projection.
    #[doc(hidden)]
    #[error("selected lexical operand storage is malformed")]
    MalformedLexicalOperand,

    /// One bounded operand-local semantic continuation retained this IP.
    #[doc(hidden)]
    #[error("operand-local semantic work yielded at ip {resume_ip}")]
    LexicalSemanticService {
        /// Exact instruction pointer whose body has not settled yet.
        resume_ip: usize,
        /// Whether source-free high-water allocation must wait before retry.
        allocation_retry: bool,
    },

    /// One rooted lexical semantic child requires complete-inventory
    /// fulfillment before the unchanged opcode can continue.
    #[doc(hidden)]
    #[error("operand-local semantic root requires settlement at ip {resume_ip}")]
    LexicalSemanticRootRequested {
        /// Exact instruction pointer whose body has not settled yet.
        resume_ip: usize,
        /// Move-only root admission retained by the interpreter holder.
        admission: LexicalSemanticRootAdmission,
    },

    /// An operand-local semantic invariant rejected the active instruction.
    #[doc(hidden)]
    #[error("operand-local semantic authority failed")]
    LexicalSemanticFailure(PreparedLexicalSemanticWorkspaceRejection),

    /// One matched GetMapElements pair requires scheduler-owned publication.
    #[doc(hidden)]
    #[error("GetMapElements requires scheduler settlement")]
    GetMapElementsSettlementRequested {
        request: GetMapElementsSettlementRequest,
    },

    /// The selected GetMapElements transaction failed closed.
    #[doc(hidden)]
    #[error("GetMapElements settlement failed: {0}")]
    GetMapElementsSettlementFailed(#[from] GetMapElementsSettlementFailure),

    /// One selected map update has retained its complete input authority.
    #[doc(hidden)]
    #[error("resident map update requires scheduler settlement")]
    MapUpdateSettlementRequested { request: MapUpdateSettlementRequest },

    /// The selected map-update admission or settlement failed closed.
    #[doc(hidden)]
    #[error("resident map update settlement failed: {0}")]
    MapUpdateSettlementFailed(#[from] MapUpdateSettlementFailure),

    /// One selected Rustler load callback retained its exact module attempt.
    #[doc(hidden)]
    #[error("resident NIF initialization requires scheduler settlement")]
    ResidentNifInitSettlementRequested { request: ResidentNifInitRequest },

    /// The selected Rustler load transaction failed closed.
    #[doc(hidden)]
    #[error("resident NIF initialization failed: {0}")]
    ResidentNifInitSettlementFailed(#[from] ResidentNifInitFailure),

    /// One selected writable construction requires scheduler-owned settlement.
    #[doc(hidden)]
    #[error("writable binary construction requires scheduler settlement")]
    WritableConstructionSettlementRequested {
        request: WritableConstructionSettlementRequest,
    },

    /// The selected writable construction transaction failed closed.
    #[doc(hidden)]
    #[error("writable binary construction settlement failed: {0}")]
    WritableConstructionSettlementFailed(#[from] WritableConstructionSettlementFailure),

    /// One selected `bs_init_writable` requires scheduler-owned allocation.
    #[doc(hidden)]
    #[error("writable binary initialization requires scheduler settlement")]
    WritableInitializationRequested {
        request: WritableInitializationRequest,
    },

    /// The selected `bs_init_writable` heap transaction failed closed.
    #[doc(hidden)]
    #[error("writable binary initialization failed: {0}")]
    WritableInitializationFailed(#[from] WritableInitializationFailure),

    /// A selected `trace_pattern` source must be detached before compilation.
    #[doc(hidden)]
    #[error("selected trace-pattern source requires owned detachment")]
    SelectedTracePatternSourceRequested {
        /// Exact one-shot request consumed by the scheduler.
        request: SelectedTracePatternSourceRequest,
    },

    /// One selected call event must publish before the callee body can run.
    #[doc(hidden)]
    #[error("selected call trace requires destination publication")]
    SelectedCallTraceEmissionRequested {
        /// Exact one-shot request consumed by the scheduler.
        request: SelectedCallTraceEmissionRequest,
    },
    /// One selected send must publish trace and payload phases before replay.
    #[error("selected send settlement requested")]
    SelectedSendRequested {
        /// Exact same-IP request.
        request: SelectedSendRequest,
    },

    /// One bounded `erlang:send/3` options slice retained its exact cursor.
    #[doc(hidden)]
    #[error("selected send options yielded at ip {resume_ip}")]
    SelectedSendOptionsPending {
        /// Exact external-call instruction retried on the next run slice.
        resume_ip: usize,
    },

    /// One runtime debugger event must publish before its result can return.
    #[doc(hidden)]
    #[error("runtime debugger send settlement requested")]
    RuntimeDebuggerSendRequested {
        /// Exact resident stateless-BIF holder request.
        request: RuntimeDebuggerSendRequest,
    },

    /// One selected classic-inet reader must quiesce before mailbox transfer.
    #[doc(hidden)]
    #[error("selected inet controlling-process transfer requested")]
    SelectedInetControlRequested {
        /// Exact provider, completion, and caller continuation.
        request: SelectedInetControlRequest,
    },

    /// One bounded selected trace compiler or evaluator yielded.
    #[doc(hidden)]
    #[error("selected trace semantic work yielded at ip {resume_ip}")]
    SelectedTraceSemanticService {
        /// Exact call instruction retried after the continuation advances.
        resume_ip: usize,
        /// Host-only capacity could not be grown during this slice.
        allocation_retry: bool,
    },

    /// The selected trace source request or compiler contract failed.
    #[doc(hidden)]
    #[error("selected trace-pattern source failed: {0}")]
    SelectedTracePatternSourceFailed(#[source] SelectedTracePatternSourceFailure),

    /// The source or semantic owner for one match-spec test failed closed.
    #[doc(hidden)]
    #[error("selected match-spec test source failed: {0}")]
    SelectedMatchSpecSourceFailed(#[source] SelectedMatchSpecSourceFailure),

    /// The selected call-trace publication contract failed closed.
    #[doc(hidden)]
    #[error("selected call-trace publication failed: {0}")]
    SelectedCallTraceEmissionFailed(#[source] SelectedCallTraceEmissionFailure),
    /// Selected send preparation or publication failed closed.
    #[error("selected send failed: {0}")]
    SelectedSendFailed(#[source] SelectedSendFailure),

    /// A synchronous native import reached work owned by the scheduler.
    ///
    /// The nested dispatcher emits this before lifecycle or external-service
    /// state changes. Its inline boundary converts it to the documented
    /// `inline_apply_suspended` Erlang error without retaining a continuation.
    #[doc(hidden)]
    #[error("inline apply requires a scheduler continuation")]
    InlineApplyContinuationRequired,

    /// A branch or call targeted a label not present in the module.
    #[error("invalid label: {0:?}")]
    InvalidLabel(Label),

    /// A type-test or equality guard failed but no fail label was provided.
    #[error("guard failed with no branch label")]
    GuardFailedNoBranch,

    /// An owner-independent selected exception completed physical process
    /// close and may cross the public scheduler boundary.
    #[doc(hidden)]
    #[error("uncaught exception: {0:?}")]
    OwnedUncaughtException(OwnedUncaughtException),

    /// A register index is out of bounds. Indicates an IR consistency bug.
    ///
    /// Per `docs/stewardship/resilience.md`: fail-fast at framework invariants.
    /// A register reference that exceeds the allocated file is a DREAM bug,
    /// not valid bytecode; returning `Err` here surfaces it immediately.
    #[error("register out of bounds: {reg:?}")]
    RegisterOutOfBounds {
        /// The out-of-range register reference.
        reg: Register,
    },

    /// The requested function was not found in the module.
    #[error("function not found: {name:?}/{arity}")]
    FunctionNotFound {
        /// The atom index of the function name.
        name: AtomIndex,
        /// The expected arity.
        arity: u32,
    },

    /// The process executed a `wait` instruction with an empty mailbox.
    ///
    /// This is not an error; it is the normal path for a process blocking on
    /// a receive. The scheduler handles this by parking the process and
    /// resuming it at `resume_ip` when a message arrives.
    ///
    /// The `resume_ip` is the instruction offset of the `LoopRec` instruction
    /// that heads the receive loop (the instruction to jump to on wake-up).
    #[error("process waiting for message (resume ip: {resume_ip})")]
    WaitingForMessage {
        /// Instruction pointer to resume at when a message arrives.
        ///
        /// This is the resolved offset of the `LoopRec` label, not the `Wait`
        /// label itself. The scheduler stores this in the `Task` so the process
        /// resumes from the correct point.
        resume_ip: usize,
    },

    /// The process exhausted its reduction budget (or called `erlang:yield/0`)
    /// at a reduction boundary and surrendered the scheduler slot.
    ///
    /// This is not an error; it is BEAM's cooperative-preemption path. The
    /// scheduler re-enqueues the process as `Runnable` (it is NOT parked, unlike
    /// [`Self::WaitingForMessage`]) and resumes it at `resume_ip` on a later
    /// slot, after running other runnable processes.
    ///
    /// `resume_ip` is the instruction that was about to execute when the budget
    /// hit zero -- the yield check fires before the instruction body runs, so
    /// the process resumes by re-fetching and executing that same instruction.
    ///
    /// OTP checks the process reduction budget at function-call boundaries and
    /// reschedules when it is exhausted. OTP's loader instead rewrites every
    /// external `erlang:yield/0` call form to `i_yield`, which publishes `true`,
    /// saves the next continuation, and returns to the scheduler (`emu/ops.tab`
    /// and `emu/trace_instrs.tab`). DREAM's default path emulates that boundary
    /// by exhausting this budget explicitly.
    #[error("process yielded (resume ip: {resume_ip})")]
    Yielded {
        /// Instruction pointer to resume at when the scheduler reschedules the
        /// process. Points at the not-yet-executed instruction at the moment of
        /// the yield.
        resume_ip: usize,
    },

    /// Instruction preparation needs scheduler service before execution can
    /// continue at the original source. This does not establish a scheduling
    /// checkpoint, even when earlier collection spent the live allowance.
    #[doc(hidden)]
    #[error("instruction requires scheduler service (resume ip: {resume_ip})")]
    InstructionService {
        /// The unchanged or already-committed continuation in its saved owner.
        resume_ip: usize,
    },

    /// Immutable sources need guard-free retirement before another instruction.
    /// This preserves the current reduction budget and does not surrender the
    /// invoking scheduler slot. The scheduler must end its resident lease,
    /// retire the detached cohort, and qualify the same owner before resuming.
    #[doc(hidden)]
    #[error("resident sources require retirement (resume ip: {resume_ip})")]
    ResidentSourceRetirementRequired {
        /// The unchanged next instruction in the retained dispatch owner.
        resume_ip: usize,
    },

    /// A selected yielding BIF owns its continuation and is ready to execute
    /// in the current withdrawn scheduler slot. This handoff is not a yield;
    /// only the continuation can decide to surrender the slot.
    #[doc(hidden)]
    #[error("resident yielding BIF is ready to resume")]
    ResidentYieldingBifReady,

    /// A module operand requires scheduler-owned resident materialization.
    ///
    /// The instruction has performed no semantic side effect and must be
    /// retried at the request's exact IP after the scheduler publishes its
    /// private resident cohort.
    #[doc(hidden)]
    #[error("module operand requires resident materialization")]
    OperandMaterializationRequested {
        /// Move-only exact-owner request consumed by the scheduler.
        request: OperandMaterializationRequest,
    },

    /// The private operand request or holder contract was violated.
    #[doc(hidden)]
    #[error("operand materialization failed: {0}")]
    OperandMaterializationFailed(#[source] OperandMaterializationFailure),

    /// One activated cons must be projected under scheduler root authority.
    ///
    /// The instruction has reserved every destination but has not written a
    /// register or advanced its instruction pointer. The request retains the
    /// exact activated owner and can be retried without replaying a committed
    /// opcode effect.
    #[doc(hidden)]
    #[error("activated list deconstruction requires resident settlement")]
    ListDeconstructionRequested {
        /// Move-only exact-owner projection request.
        request: ListDeconstructionRequest,
    },

    /// The activated list projection could not preserve its atomic terminal.
    #[doc(hidden)]
    #[error("list deconstruction failed: {0}")]
    ListDeconstructionFailed(#[source] ListDeconstructionFailure),
    /// One activated tuple child must be projected under scheduler root authority.
    ///
    /// The instruction has reserved its destination and continuation but has
    /// not published either. The exact activated owner remains in the request
    /// across scheduler capacity retry.
    #[doc(hidden)]
    #[error("activated tuple element requires resident settlement")]
    TupleElementProjectionRequested {
        /// Move-only exact-owner projection request.
        request: TupleElementProjectionRequest,
    },
    /// The activated tuple projection could not preserve its atomic terminal.
    #[doc(hidden)]
    #[error("tuple-element projection failed: {0}")]
    TupleElementProjectionFailed(#[source] TupleElementProjectionFailure),

    /// One validated `update_record` requires a scheduler-owned shallow build.
    ///
    /// Every source coordinate, destination reservation, and continuation is
    /// complete before this request exists. No register or instruction effect
    /// has committed, so capacity refusal may retry the exact request.
    #[doc(hidden)]
    #[error("update_record requires resident settlement")]
    UpdateRecordMaterializationRequested {
        /// Move-only exact-owner shallow tuple-update request.
        request: UpdateRecordMaterializationRequest,
    },

    /// The selected shallow tuple-update transaction was rejected.
    #[doc(hidden)]
    #[error("update_record settlement failed: {0}")]
    UpdateRecordMaterializationFailed(#[source] UpdateRecordMaterializationFailure),

    /// One selected `persistent_term` call requires scheduler-owned table and
    /// process-heap settlement.
    #[doc(hidden)]
    #[error("persistent-term operation requires resident settlement")]
    PersistentTermSettlementRequested {
        request: ResidentPersistentTermRequest,
    },

    /// A selected persistent-term transaction could not preserve its terminal.
    #[doc(hidden)]
    #[error("persistent-term settlement failed: {0}")]
    PersistentTermSettlementFailed(#[source] ResidentPersistentTermFailure),

    /// One selected ordinary ETS call requires table and heap settlement.
    #[doc(hidden)]
    #[error("ETS operation requires resident settlement")]
    EtsSettlementRequested { request: ResidentEtsRequest },

    /// A selected ETS point transaction could not preserve its terminal.
    #[doc(hidden)]
    #[error("ETS settlement failed: {0}")]
    EtsSettlementFailed(#[source] ResidentEtsFailure),

    /// The exact message selected by `loop_rec` must complete its trace-first
    /// removal under the scheduler's complete running root inventory.
    #[doc(hidden)]
    #[error("selected receive candidate requires scheduler settlement")]
    ResidentReceiveRemovalRequested {
        /// Rootless request correlated with the task-private candidate holder.
        request: ResidentReceiveRemovalRequest,
    },

    /// `loop_rec` could not reserve its destination before inspecting mail.
    ///
    /// No mailbox read, cursor advance, or opcode effect has occurred. The
    /// scheduler parks this same-IP instruction behind the receive Service and
    /// retries after capacity changes.
    #[doc(hidden)]
    #[error("selected receive destination requires scheduler service")]
    ResidentReceiveService {
        /// Exact unexecuted `loop_rec` coordinate.
        resume_ip: usize,
        /// Whether the retry should wait for capacity/backoff.
        allocation_retry: bool,
    },

    /// The selected receive candidate or its trace-first transaction failed.
    #[doc(hidden)]
    #[error("selected receive settlement failed: {0}")]
    ResidentReceiveFailed(#[source] ResidentReceiveFailure),

    /// A `select_val` table requires one scheduler-owned resident batch.
    ///
    /// No branch or instruction effect has committed. The scheduler installs
    /// the exact activated case cohort, selects the target under the process
    /// term scope, and retries this instruction at the same IP.
    #[doc(hidden)]
    #[error("select_val requires resident materialization")]
    SelectValMaterializationRequested {
        /// Move-only exact-owner request consumed by the scheduler.
        request: SelectValMaterializationRequest,
    },

    /// The private `select_val` request, holder, or comparison was rejected.
    #[doc(hidden)]
    #[error("select_val materialization failed: {0}")]
    SelectValMaterializationFailed(#[source] SelectValMaterializationFailure),

    /// A fresh native record requires one scheduler-owned resident build.
    #[doc(hidden)]
    #[error("put_record requires resident materialization")]
    PutRecordMaterializationRequested {
        /// Move-only exact-owner request consumed by the scheduler.
        request: PutRecordMaterializationRequest,
    },

    /// The private fresh-record transaction was rejected.
    #[doc(hidden)]
    #[error("put_record materialization failed: {0}")]
    PutRecordMaterializationFailed(#[source] PutRecordMaterializationFailure),

    /// Runtime module metadata requires one fused scheduler-owned term build.
    ///
    /// No call effect has committed. The scheduler publishes the complete
    /// answer and retries this exact call site at the same instruction.
    #[doc(hidden)]
    #[error("module info requires resident materialization")]
    ModuleInfoMaterializationRequested {
        /// Move-only exact-generation request consumed by the scheduler.
        request: ModuleInfoMaterializationRequest,
    },

    /// The private module-info request or transaction contract was violated.
    #[doc(hidden)]
    #[error("module-info materialization failed: {0}")]
    ModuleInfoMaterializationFailed(#[source] ModuleInfoMaterializationFailure),

    /// One complete process-resident exception requires scheduler-owned build.
    ///
    /// The interpreter has committed no exception, register, stack, or
    /// instruction effect. The scheduler consumes the exact root selection,
    /// builds every exception role in one transaction, and then re-enters the
    /// dispatcher so ordinary catch or uncaught routing can consume it.
    #[doc(hidden)]
    #[error("resident exception requires atomic materialization")]
    ResidentExceptionMaterializationRequested {
        /// Move-only request consumed by the scheduler terminal.
        request: ResidentExceptionMaterializationRequest,
    },

    /// The private resident-exception request or transaction was rejected.
    #[doc(hidden)]
    #[error("resident exception materialization failed: {0}")]
    ResidentExceptionMaterializationFailed(#[source] ResidentExceptionMaterializationFailure),

    /// One installed resident exception requires scheduler-owned catch unwind.
    ///
    /// The interpreter has selected the exact catch continuation and prepared
    /// the complete symbolic stacktrace plan without mutating registers or
    /// stacks. The scheduler builds the caught outputs while the exception
    /// holder remains in the complete running root inventory.
    #[doc(hidden)]
    #[error("resident exception requires atomic catch unwind")]
    ResidentExceptionUnwindRequested {
        /// Move-only unwind request consumed by the scheduler terminal.
        request: ResidentExceptionUnwindRequest,
    },

    /// The resident-exception unwind transaction was rejected.
    #[doc(hidden)]
    #[error("resident exception unwind failed: {0}")]
    ResidentExceptionUnwindFailed(#[source] ResidentExceptionUnwindFailure),

    /// One uncaught exception completed its atomic owner-safe terminal.
    ///
    /// The dying process heap no longer owns any escaping value. The
    /// scheduler consumes the purpose-shaped package for exit propagation,
    /// tracing, reporting, and any transient caller delivery.
    #[doc(hidden)]
    #[error("resident exception reached its uncaught terminal")]
    ResidentExceptionUncaughtReady {
        /// Exact class, flags, and one-backing terminal role cohort.
        terminal: ResidentExceptionUncaughtTerminal,
    },

    /// A compiler-internal re-raise published an already resident exception.
    #[doc(hidden)]
    #[error("resident exception is ready for unwind")]
    ResidentExceptionReady,

    /// A selected stateless BIF requires scheduler-owned resident dispatch.
    ///
    /// The interpreter has evaluated the exact ordered operand cohort but has
    /// not charged, called the body, installed a result, branched, or advanced
    /// the instruction. The scheduler consumes the request while the process
    /// slot remains withdrawn and retries the same IP after publication.
    #[doc(hidden)]
    #[error("stateless BIF requires resident dispatch")]
    StatelessBifDispatchRequested {
        /// Move-only exact-generation request consumed by the scheduler.
        request: ResidentStatelessBifRequest,
    },

    /// Source-free ordinary Cons construction at the same withdrawn slot.
    #[doc(hidden)]
    #[error("put_list requires fitting resident construction")]
    PutListConstructionRequested {
        /// Original opcode coordinates, with no copied execution roots.
        request: ResidentPutListRequest,
    },

    /// Source-free ordinary tuple construction at the same withdrawn slot.
    #[doc(hidden)]
    #[error("put_tuple requires fitting resident construction")]
    PutTupleConstructionRequested {
        /// Original opcode coordinates, with no copied execution roots.
        request: ResidentPutTupleRequest,
    },

    /// Source-free ordinary binary matching at the same withdrawn slot.
    #[doc(hidden)]
    #[error("bs_match requires fitting resident construction")]
    BinaryMatchConstructionRequested {
        /// Original opcode coordinates and deferred exact opcode debit.
        request: ResidentBinaryMatchRequest,
    },

    /// One selected process BIF has completed its lexical invocation.
    ///
    /// The scheduler consumes the already validated terminal and optional
    /// post-call effect under the withdrawn slot. The body is never replayed.
    ///
    /// The completion is not carried by the stop: it waits in the process,
    /// where [`ProcessImpl::take_process_bif_completion`] hands it to the
    /// scheduler. A stop that held it inline made every error type in the
    /// dispatcher 728 bytes wide.
    #[doc(hidden)]
    #[error("process BIF requires direct resident settlement")]
    ProcessBifSettlementReady,

    /// One stateless callback already ran under the original lexical lender.
    #[doc(hidden)]
    #[error("stateless BIF requires original invocation settlement")]
    StatelessBifSettlementReady {
        /// Original validated request and argument cohort identity.
        request: ResidentStatelessBifRequest,
        /// Original callback outcome, including all transaction-local pins.
        invocation: ResidentStatelessBifInvocation,
    },

    /// One selected process BIF failed before any terminal or effect became
    /// visible.
    ///
    /// The scheduler installs the resident transaction-failure exception and
    /// resumes ordinary unwind. The lexical body is never replayed.
    #[doc(hidden)]
    #[error("direct process BIF failed before publication: {failure}")]
    ProcessBifPrepublicationFailed {
        /// Exact private preparation, cost, or dispatch failure.
        failure: ResidentStatelessBifFailure,
    },

    /// One optional selected provider declined before argument mutation.
    #[doc(hidden)]
    #[error("selected process BIF provider is not installed")]
    ProcessBifNotHandled,

    /// One selected port call has completed lexical decoding and destination
    /// reservation without publishing a terminal or mutating the port table.
    ///
    /// The scheduler consumes the one-shot package under the withdrawn slot,
    /// detaches only its purpose-specific argument roles, invokes the port
    /// body once, and installs the private terminal before any visible effect.
    #[doc(hidden)]
    #[error("selected port call requires direct resident settlement")]
    ResidentPortSettlementRequested {
        /// Exact lexical coordinates and host-valued call recipe.
        request: ResidentPortSettlementRequest,
    },

    /// A selected port call failed before any terminal or port effect became
    /// visible. The lexical instruction is never replayed.
    #[doc(hidden)]
    #[error("selected port call failed before publication: {failure}")]
    ResidentPortPrepublicationFailed {
        /// Exact private decode, reservation, or settlement failure.
        failure: ResidentStatelessBifFailure,
    },

    /// The selected stateless BIF holder, root transaction, or dispatch
    /// contract was rejected.
    #[doc(hidden)]
    #[error("resident stateless BIF dispatch failed: {0}")]
    StatelessBifDispatchFailed(#[source] ResidentStatelessBifFailure),

    /// A selected introspection request could not reserve its pending holder.
    ///
    /// The boxed signal remains installed at its exact arrival slot and the
    /// scheduler nominates the same resident for a bounded service retry.
    #[doc(hidden)]
    #[error("resident introspection request admission failed")]
    ResidentIntrospectAdmissionFailed,

    /// One selected internal system task could not reserve its pending holder.
    ///
    /// The boxed task remains installed at its exact arrival slot and the
    /// scheduler nominates the same resident for a bounded service retry.
    #[doc(hidden)]
    #[error("resident internal system-task admission failed")]
    ResidentInternalSystemTaskAdmissionFailed,

    /// One selected internal system task moved into its pending holder.
    ///
    /// Signal folding stops at this exact FIFO position so target-owned service
    /// completes the accepted task before a later public system task can enter
    /// a different pending family and overtake it.
    #[doc(hidden)]
    #[error("resident internal system task reached its service boundary")]
    ResidentInternalSystemTaskServiceBoundary,

    /// One selected introspection request moved into its pending holder.
    ///
    /// Stable ingress stopped at the request's exact FIFO position. The
    /// scheduler services the target before dispatching another instruction or
    /// redriving the untouched producer suffix.
    #[doc(hidden)]
    #[error("resident introspection request reached its service boundary")]
    ResidentIntrospectServiceBoundary,

    /// An exact selected resident has process signals requiring owner service.
    ///
    /// The interpreter observes only this scalar boundary. It never takes a
    /// signal or projects a resident root; the scheduler-owned ProcessKernel
    /// folds the queue before the same instruction may resume.
    #[doc(hidden)]
    #[error("resident signal queue reached its owner service boundary")]
    ResidentSignalServiceBoundary,

    /// The process executed a `wait_timeout` with a finite, positive timeout
    /// and an empty mailbox: it must park AND arm a receive-after timer.
    ///
    /// Like [`Self::WaitingForMessage`] the process parks, but the scheduler
    /// additionally arms a `dreamvm_timer::DeliveryKind::ReceiveTimeout`
    /// timer at `now + timeout_ms`. Two wakeup paths then exist:
    /// - a message arrives first -> resume at `resume_ip` (the `LoopRec`), retry
    ///   the match, and cancel the timer if the match succeeds;
    /// - the timer fires first -> resume at `timeout_ip` (the `timeout` opcode
    ///   after `wait_timeout`), running the `after` clause.
    ///
    /// `infinity` and the message-already-present cases never produce this
    /// variant: `infinity` parks via [`Self::WaitingForMessage`] (no timer) and
    /// a present message falls through without parking. A zero timeout falls
    /// through to `timeout_ip` immediately without parking.
    ///
    /// OTP: `wait.src` / `wait.int` (`emu/msg_instrs.tab`) call
    /// `erts_set_proc_timer_*` and stash `$NEXT_INSTRUCTION` in
    /// `c_p->def_arg_reg[0]`; `wait.execute` sets `c_p->i` to the `LoopRec`
    /// label `L1` and `goto do_schedule`.
    #[error(
        "process waiting with timeout (resume ip: {resume_ip}, timeout ip: {timeout_ip}, timeout_ms: {timeout_ms})"
    )]
    WaitingForTimeout {
        /// Instruction pointer to resume at when a message arrives (the
        /// `LoopRec` label).
        resume_ip: usize,
        /// Instruction pointer to resume at when the timer fires (the `timeout`
        /// opcode immediately after `wait_timeout`).
        timeout_ip: usize,
        /// Relative timeout in monotonic milliseconds. The scheduler computes
        /// the absolute deadline as `now_ms() + timeout_ms`.
        timeout_ms: u64,
    },

    /// The process called a blocking I/O BIF that trapped (K1): the BIF spawned
    /// a tokio task to drive the async operation and registered its result
    /// channel in `dreamvm_resources::async_bif`, then signalled this trap via
    /// the trap-intent thread-local rather than blocking the scheduler thread.
    ///
    /// The scheduler parks the process in the DISTINCT `ProcessStatus::TrapWaiting`
    /// state -- NOT `Waiting`. Unlike a `receive`-parked process (which must wake
    /// on any message), a trap-parked process must wake ONLY when its async op
    /// completes: its IP is already advanced past the call and `X[0]` holds a
    /// placeholder, so a message/signal/monitor-DOWN arriving mid-trap must not
    /// resume it (that would yield the placeholder instead of the real result).
    /// When the op completes, `resume_completed_traps` writes the result into
    /// `X[0]` and resumes at `resume_ip`. See `docs/design/scheduler/concurrency-run-loop.md`.
    ///
    /// `resume_ip` is the instruction *after* the `CallExt`/`CallExtOnly` that
    /// invoked the trapping BIF -- the same offset a synchronous BIF would
    /// advance to, so on resume the process continues exactly as if the BIF had
    /// returned its value directly.
    ///
    /// This is DREAM's analogue of OTP's `ERTS_BIF_YIELD` / trap convention
    /// (`erts/emulator/beam/bif.h`): a BIF that cannot complete in one slice
    /// sets up a continuation and yields the scheduler.
    #[error("process trapped on async BIF (resume ip: {resume_ip})")]
    Trapped {
        /// Instruction pointer to resume at when the async operation completes.
        resume_ip: usize,
        /// In-flight trap future. Produced by a `NativeOutcome::Trap` BIF; always
        /// present (the global-registry bridge state was removed in task #4
        /// chunk 6).
        future: DebugFuture,
    },

    /// A local fun reached its old generation while purge scan has closed
    /// entry. The scheduler waits without advancing IP, then retries the same
    /// call after abort or completion re-resolves the registry state.
    #[error("callable generation pending purge (resume ip: {resume_ip})")]
    CallablePurgePending {
        /// Instruction to re-execute after the purge attempt resolves.
        resume_ip: usize,
    },

    /// A direct code mutation reached an exact module activation reservation.
    /// The scheduler parks on that reservation and replays this instruction
    /// without charging it twice.
    #[doc(hidden)]
    #[error("module activation reservation pending (resume ip: {resume_ip})")]
    ModuleActivationPending {
        /// Instruction to replay after the reservation resolves.
        resume_ip: usize,
    },

    /// The scheduler could not publish the exact activation wait into the
    /// process trap slot. The interpreter sidecar has already been consumed.
    #[doc(hidden)]
    #[error("module activation retry trap installation failed")]
    ModuleActivationRetryInstallFailed,

    /// The process requested either hibernate lifecycle.
    ///
    /// [`HibernateContinuation::ResumeCaller`] preserves the current call
    /// stack and higher-order continuation for `erlang:hibernate/0`.
    /// [`HibernateContinuation::ResumeMfa`] discards both before installing
    /// the `erlang:hibernate/3` target MFA. The scheduler derives the exact
    /// live X-register prefix from this typed value, validates the lifecycle
    /// handoff, performs the shared full sweep, and parks the process.
    #[error("process hibernating ({continuation:?})")]
    Hibernate {
        /// Complete continuation contract prepared by the interpreter.
        continuation: HibernateContinuation,
    },

    /// A cross-module call/apply targeted a module that is not in the
    /// `module_table`: the auto-load hook (D1b). This is NOT a fault and NOT yet
    /// `undef`; it is the interpreter's analogue of OTP's
    /// `error_handler:undefined_function/3` trap. The scheduler resolves
    /// `module` on the code path, loads + registers it, then RE-RUNS the slot at
    /// `resume_ip` (the SAME call instruction) so the now-loaded module
    /// dispatches normally. Only if the code server cannot resolve the `.beam`
    /// does the scheduler inject the real `undef` exception and re-run, so the
    /// caller's `fail`/catch semantics apply unchanged.
    ///
    /// `resume_ip` is the offset of the call/apply instruction itself (NOT the
    /// instruction after it): on resume the dispatch loop re-fetches and
    /// re-executes that instruction, this time finding the module present.
    ///
    /// OTP: when the loader has no export for an MFA, the emulator calls
    /// `error_handler:undefined_function(Module, Func, Args)`, which calls
    /// `code:ensure_loaded(Module)` and, on success, re-applies the MFA
    /// (`lib/kernel/src/error_handler.erl:undefined_function/3`). DREAM hoists
    /// the `ensure_loaded` step to the scheduler (the code server lives at the
    /// same layer but the interpreter does not depend on it) and re-runs the
    /// instruction in place of re-applying.
    #[error("module not loaded (auto-load): {module:?} (resume ip: {resume_ip})")]
    ModuleNotLoaded {
        /// The target module atom whose `.beam` must be resolved + loaded.
        module: AtomIndex,
        /// Instruction pointer to resume at after the module is loaded -- the
        /// offset of the call/apply instruction itself, re-executed in place.
        resume_ip: usize,
    },

    /// The halt-caller process terminated at the `erlang:halt` site (GAP-12 /
    /// BEAM-compat halt-signal fix).
    ///
    /// Produced by `finalize_step` for `DispatchStep::HaltCaller`. Distinct from
    /// `Ok(return_value)` (which is produced for normal `DispatchStep::Halt` exits)
    /// so the scheduler can use the halt-specific resident-owner walk, which
    /// does not propagate DOWN and EXIT signals
    /// to the halting process's monitors and links.
    ///
    /// OTP semantics: `erts_halt` / `erts_exit` in C BEAM bypass
    /// `erts_do_exit_process` entirely -- the VM is going away, so no
    /// per-process signal propagation runs for the halting process.
    /// `spawn_monitor`-ers receive NO DOWN message; linked processes receive
    /// NO EXIT signal. Only the VM-level exit (the `HaltRequested` run-result)
    /// surfaces.
    ///
    /// The scheduler handles this by doing resource cleanup (ports, ETS,
    /// sockets) and removing the process from the table, but skipping the
    /// `exit_process` call that would fan out signals to monitors and links.
    #[error("halt-caller terminated at erlang:halt site")]
    HaltCalled,

    /// A selected scheduler drive stopped with one heap-independent exit value.
    ///
    /// This variant is used only after the process resident has retired. It
    /// preserves the exact node-termination or halt value without recovering a
    /// legacy owning term or retaining any process heap coordinate.
    #[doc(hidden)]
    #[error("scheduler drive terminated with an owned exit value")]
    OwnedExit {
        /// Exact heap-independent exit value.
        reason: OwnedTerm,
    },
}

impl From<OperandMaterializationFailure> for InterpError {
    fn from(failure: OperandMaterializationFailure) -> Self {
        Self::OperandMaterializationFailed(failure)
    }
}

impl From<ListDeconstructionFailure> for InterpError {
    fn from(failure: ListDeconstructionFailure) -> Self {
        Self::ListDeconstructionFailed(failure)
    }
}

impl From<TupleElementProjectionFailure> for InterpError {
    fn from(failure: TupleElementProjectionFailure) -> Self {
        Self::TupleElementProjectionFailed(failure)
    }
}

impl From<UpdateRecordMaterializationFailure> for InterpError {
    fn from(failure: UpdateRecordMaterializationFailure) -> Self {
        Self::UpdateRecordMaterializationFailed(failure)
    }
}

impl From<ResidentPersistentTermFailure> for InterpError {
    fn from(failure: ResidentPersistentTermFailure) -> Self {
        Self::PersistentTermSettlementFailed(failure)
    }
}

impl From<ResidentReceiveFailure> for InterpError {
    fn from(failure: ResidentReceiveFailure) -> Self {
        Self::ResidentReceiveFailed(failure)
    }
}

impl From<SelectValMaterializationFailure> for InterpError {
    fn from(failure: SelectValMaterializationFailure) -> Self {
        Self::SelectValMaterializationFailed(failure)
    }
}

impl From<PutRecordMaterializationFailure> for InterpError {
    fn from(failure: PutRecordMaterializationFailure) -> Self {
        Self::PutRecordMaterializationFailed(failure)
    }
}

impl From<ModuleInfoMaterializationFailure> for InterpError {
    fn from(failure: ModuleInfoMaterializationFailure) -> Self {
        Self::ModuleInfoMaterializationFailed(failure)
    }
}

impl From<SelectedTracePatternSourceFailure> for InterpError {
    fn from(failure: SelectedTracePatternSourceFailure) -> Self {
        Self::SelectedTracePatternSourceFailed(failure)
    }
}

impl From<SelectedCallTraceEmissionFailure> for InterpError {
    fn from(failure: SelectedCallTraceEmissionFailure) -> Self {
        Self::SelectedCallTraceEmissionFailed(failure)
    }
}

impl From<SelectedSendFailure> for InterpError {
    fn from(failure: SelectedSendFailure) -> Self {
        Self::SelectedSendFailed(failure)
    }
}

impl From<ResidentStatelessBifFailure> for InterpError {
    fn from(failure: ResidentStatelessBifFailure) -> Self {
        Self::StatelessBifDispatchFailed(failure)
    }
}

// A stop travels by value through every `?` frame between the dispatcher and
// the scheduler, so its width is a cost of every stop. Moving the process-BIF
// completion into the process took it from 728 to 576 bytes. The widest
// remaining variant is `StatelessBifSettlementReady` (a 192-byte request and a
// 384-byte invocation); each variant over 56 bytes is a candidate for the same
// treatment, with the target of 64 bytes. Lower this bound with each one.
const _: () = assert!(std::mem::size_of::<InterpError>() <= 576);

impl InterpError {
    /// The variant's name, for stop counters and diagnostics. Allocation-free.
    #[doc(hidden)]
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NativeLocalCallEntryRequested(..) => "NativeLocalCallEntryRequested",
            #[cfg(feature = "scoped-transaction-jit")]
            Self::NativeTransactionEntryRequested(..) => "NativeTransactionEntryRequested",
            Self::InstructionPointerOutOfRange { .. } => "InstructionPointerOutOfRange",
            Self::UnsupportedInstruction { .. } => "UnsupportedInstruction",
            Self::ForeignActivatedOperand => "ForeignActivatedOperand",
            Self::MissingLexicalTermLender => "MissingLexicalTermLender",
            Self::LexicalSemanticWorkspaceRequested { .. } => "LexicalSemanticWorkspaceRequested",
            Self::MalformedLexicalOperand => "MalformedLexicalOperand",
            Self::LexicalSemanticService { .. } => "LexicalSemanticService",
            Self::LexicalSemanticRootRequested { .. } => "LexicalSemanticRootRequested",
            Self::LexicalSemanticFailure(..) => "LexicalSemanticFailure",
            Self::GetMapElementsSettlementRequested { .. } => "GetMapElementsSettlementRequested",
            Self::GetMapElementsSettlementFailed(..) => "GetMapElementsSettlementFailed",
            Self::MapUpdateSettlementRequested { .. } => "MapUpdateSettlementRequested",
            Self::MapUpdateSettlementFailed(..) => "MapUpdateSettlementFailed",
            Self::ResidentNifInitSettlementRequested { .. } => "ResidentNifInitSettlementRequested",
            Self::ResidentNifInitSettlementFailed(..) => "ResidentNifInitSettlementFailed",
            Self::WritableConstructionSettlementRequested { .. } => {
                "WritableConstructionSettlementRequested"
            }
            Self::WritableConstructionSettlementFailed(..) => {
                "WritableConstructionSettlementFailed"
            }
            Self::WritableInitializationRequested { .. } => "WritableInitializationRequested",
            Self::WritableInitializationFailed(..) => "WritableInitializationFailed",
            Self::SelectedTracePatternSourceRequested { .. } => {
                "SelectedTracePatternSourceRequested"
            }
            Self::SelectedCallTraceEmissionRequested { .. } => "SelectedCallTraceEmissionRequested",
            Self::SelectedSendRequested { .. } => "SelectedSendRequested",
            Self::SelectedSendOptionsPending { .. } => "SelectedSendOptionsPending",
            Self::RuntimeDebuggerSendRequested { .. } => "RuntimeDebuggerSendRequested",
            Self::SelectedInetControlRequested { .. } => "SelectedInetControlRequested",
            Self::SelectedTraceSemanticService { .. } => "SelectedTraceSemanticService",
            Self::SelectedTracePatternSourceFailed(..) => "SelectedTracePatternSourceFailed",
            Self::SelectedMatchSpecSourceFailed(..) => "SelectedMatchSpecSourceFailed",
            Self::SelectedCallTraceEmissionFailed(..) => "SelectedCallTraceEmissionFailed",
            Self::SelectedSendFailed(..) => "SelectedSendFailed",
            Self::InlineApplyContinuationRequired => "InlineApplyContinuationRequired",
            Self::InvalidLabel(..) => "InvalidLabel",
            Self::GuardFailedNoBranch => "GuardFailedNoBranch",
            Self::OwnedUncaughtException(..) => "OwnedUncaughtException",
            Self::RegisterOutOfBounds { .. } => "RegisterOutOfBounds",
            Self::FunctionNotFound { .. } => "FunctionNotFound",
            Self::WaitingForMessage { .. } => "WaitingForMessage",
            Self::Yielded { .. } => "Yielded",
            Self::InstructionService { .. } => "InstructionService",
            Self::ResidentSourceRetirementRequired { .. } => "ResidentSourceRetirementRequired",
            Self::ResidentYieldingBifReady => "ResidentYieldingBifReady",
            Self::OperandMaterializationRequested { .. } => "OperandMaterializationRequested",
            Self::OperandMaterializationFailed(..) => "OperandMaterializationFailed",
            Self::ListDeconstructionRequested { .. } => "ListDeconstructionRequested",
            Self::ListDeconstructionFailed(..) => "ListDeconstructionFailed",
            Self::TupleElementProjectionRequested { .. } => "TupleElementProjectionRequested",
            Self::TupleElementProjectionFailed(..) => "TupleElementProjectionFailed",
            Self::UpdateRecordMaterializationRequested { .. } => {
                "UpdateRecordMaterializationRequested"
            }
            Self::UpdateRecordMaterializationFailed(..) => "UpdateRecordMaterializationFailed",
            Self::PersistentTermSettlementRequested { .. } => "PersistentTermSettlementRequested",
            Self::PersistentTermSettlementFailed(..) => "PersistentTermSettlementFailed",
            Self::EtsSettlementRequested { .. } => "EtsSettlementRequested",
            Self::EtsSettlementFailed(..) => "EtsSettlementFailed",
            Self::ResidentReceiveRemovalRequested { .. } => "ResidentReceiveRemovalRequested",
            Self::ResidentReceiveService { .. } => "ResidentReceiveService",
            Self::ResidentReceiveFailed(..) => "ResidentReceiveFailed",
            Self::SelectValMaterializationRequested { .. } => "SelectValMaterializationRequested",
            Self::SelectValMaterializationFailed(..) => "SelectValMaterializationFailed",
            Self::PutRecordMaterializationRequested { .. } => "PutRecordMaterializationRequested",
            Self::PutRecordMaterializationFailed(..) => "PutRecordMaterializationFailed",
            Self::ModuleInfoMaterializationRequested { .. } => "ModuleInfoMaterializationRequested",
            Self::ModuleInfoMaterializationFailed(..) => "ModuleInfoMaterializationFailed",
            Self::ResidentExceptionMaterializationRequested { .. } => {
                "ResidentExceptionMaterializationRequested"
            }
            Self::ResidentExceptionMaterializationFailed(..) => {
                "ResidentExceptionMaterializationFailed"
            }
            Self::ResidentExceptionUnwindRequested { .. } => "ResidentExceptionUnwindRequested",
            Self::ResidentExceptionUnwindFailed(..) => "ResidentExceptionUnwindFailed",
            Self::ResidentExceptionUncaughtReady { .. } => "ResidentExceptionUncaughtReady",
            Self::ResidentExceptionReady => "ResidentExceptionReady",
            Self::StatelessBifDispatchRequested { .. } => "StatelessBifDispatchRequested",
            Self::PutListConstructionRequested { .. } => "PutListConstructionRequested",
            Self::PutTupleConstructionRequested { .. } => "PutTupleConstructionRequested",
            Self::BinaryMatchConstructionRequested { .. } => "BinaryMatchConstructionRequested",
            Self::ProcessBifSettlementReady => "ProcessBifSettlementReady",
            Self::StatelessBifSettlementReady { .. } => "StatelessBifSettlementReady",
            Self::ProcessBifPrepublicationFailed { .. } => "ProcessBifPrepublicationFailed",
            Self::ProcessBifNotHandled => "ProcessBifNotHandled",
            Self::ResidentPortSettlementRequested { .. } => "ResidentPortSettlementRequested",
            Self::ResidentPortPrepublicationFailed { .. } => "ResidentPortPrepublicationFailed",
            Self::StatelessBifDispatchFailed(..) => "StatelessBifDispatchFailed",
            Self::ResidentIntrospectAdmissionFailed => "ResidentIntrospectAdmissionFailed",
            Self::ResidentInternalSystemTaskAdmissionFailed => {
                "ResidentInternalSystemTaskAdmissionFailed"
            }
            Self::ResidentInternalSystemTaskServiceBoundary => {
                "ResidentInternalSystemTaskServiceBoundary"
            }
            Self::ResidentIntrospectServiceBoundary => "ResidentIntrospectServiceBoundary",
            Self::ResidentSignalServiceBoundary => "ResidentSignalServiceBoundary",
            Self::WaitingForTimeout { .. } => "WaitingForTimeout",
            Self::Trapped { .. } => "Trapped",
            Self::CallablePurgePending { .. } => "CallablePurgePending",
            Self::ModuleActivationPending { .. } => "ModuleActivationPending",
            Self::ModuleActivationRetryInstallFailed => "ModuleActivationRetryInstallFailed",
            Self::Hibernate { .. } => "Hibernate",
            Self::ModuleNotLoaded { .. } => "ModuleNotLoaded",
            Self::HaltCalled => "HaltCalled",
            Self::OwnedExit { .. } => "OwnedExit",
        }
    }
}

// A stop travels by value through every `?` frame between the dispatcher and
// the scheduler, so its width is a cost of every stop. Moving the process-BIF
// completion into the process took it from 728 to 576 bytes. The widest
// remaining variant is `StatelessBifSettlementReady` (a 192-byte request and a
// 384-byte invocation); each variant over 56 bytes is a candidate for the same
// treatment, with the target of 64 bytes. Lower this bound with each one.
const _: () = assert!(std::mem::size_of::<InterpError>() <= 576);

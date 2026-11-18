//! Resident stateless BIF requests, holders and settlement.

use crate::*;

#[allow(
    clippy::large_enum_variant,
    reason = "completed move-only invocation must leave the lender without allocating"
)]
pub(crate) enum InlineYoungCursorSettlement {
    Direct,
    Replay,
    Pending(ResidentStatelessBifInvocation),
}

fn read_flat_map_entries_on_scope(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    map_word: dreamvm_term::ExecutionWord,
    keys_out: &mut [dreamvm_term::ExecutionWord; 32],
    values_out: &mut [dreamvm_term::ExecutionWord; 32],
) -> Option<usize> {
    let mut keys_tuple = scope.nil();
    if !scope
        .project_flat_map_keys_into(map_word, &mut keys_tuple)
        .ok()?
    {
        return None;
    }
    if keys_tuple == scope.empty_tuple() {
        return Some(0);
    }
    let arity = scope
        .with_term_ref(keys_tuple, |term| term.tuple_arity())
        .ok()?
        .ok()??;
    if arity == 0 || arity > 32 {
        return None;
    }
    for (index, slot) in keys_out[..arity].iter_mut().enumerate() {
        if !scope
            .project_tuple_element_into(keys_tuple, index, slot)
            .ok()?
        {
            return None;
        }
    }
    match scope
        .flat_map_lookup_immediates(map_word, &keys_out[..arity], Some(&mut values_out[..arity]))
        .ok()?
    {
        dreamvm_term::FlatMapImmediateLookup::Matched => Some(arity),
        _ => None,
    }
}

// Both preparation readers share one exclusive scope loan. RefCell keeps that
// loan local to synchronous preparation, before the young cursor opens.
fn prepare_young_cursor(
    writer: &mut dyn dreamvm_bif_traits::NativeYoungCursorWriter,
    args: &[dreamvm_term::ExecutionWord],
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
) -> bool {
    let nil = scope.nil();
    let scope = std::cell::RefCell::new(scope);
    let mut flat_map_entries = |map, keys: &mut [_; 32], values: &mut [_; 32]| {
        read_flat_map_entries_on_scope(&mut scope.borrow_mut(), map, keys, values)
    };
    let mut flat_map_exact_entries = |map, keys: &mut [_; 32], values: &mut [_; 32]| {
        scope
            .borrow_mut()
            .project_flat_map_exact_entries_into(map, keys, values)
            .ok()
            .flatten()
    };
    writer.prepare(&mut dreamvm_bif_traits::NativeYoungCursorPrepare {
        args,
        nil,
        flat_map_entries: &mut flat_map_entries,
        flat_map_exact_entries: &mut flat_map_exact_entries,
    })
}

/// Exact interpreter route that requested one selected stateless BIF.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentStatelessBifSite {
    /// Non-tail `call_ext` dispatch.
    CallExt,
    /// Tail `call_ext_only` or `call_ext_last` dispatch.
    CallExtOnly,
    /// Tail dynamic apply or external-fun dispatch, without a wrapper Return.
    TailApply,
    /// Tail local NIF-entry intercept.
    NifStartBifIntercept,
    /// Inline `bif` opcode.
    Bif,
    /// Inline GC-aware `gc_bif` opcode.
    GcBif,
}

impl ResidentStatelessBifSite {
    /// Whether the operation belongs to the current function's instruction
    /// body rather than an admitted call entry.
    #[must_use]
    pub const fn is_inline(self) -> bool {
        matches!(self, Self::Bif | Self::GcBif)
    }
}

/// Exact registration pole selected for one resident BIF request.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentBifTarget {
    /// Stateless lexical inventory row.
    Stateless(BifRef),
    /// One explicitly admitted selected process BIF reached through an inline
    /// `Bif` or `GcBif` opcode with arbitrary X, Y, or literal operands.
    InlineProcessBif(dreamvm_process::ProcessBifIndex),
    /// Process-owned dictionary semantics selected by one registered BIF row.
    ProcessDictionary {
        /// Exact table row retained for reduction accounting.
        bif: BifRef,
        /// Exact dictionary operation named by that row.
        operation: ProcessDictionaryOperation,
    },
    /// DREAM's resident `init:get_argument/1` compatibility intercept.
    InitGetArgument,
    /// One arbitrary-key init configuration cache transaction.
    InitConfigFd { set: bool },
    /// One authored atomic code-load batch awaiting immutable input detachment.
    CodeAtomicLoad,
    /// DREAM's resident `erlang:system_info(sequential_tracer)` result.
    SystemInfoSequentialTracer,
    /// The VM-owned `erlang:system_flag(system_logger, Value)` transaction.
    SystemLoggerSwap,
    /// DREAM's resident synchronous `net_kernel:start/stop` result.
    NetKernelStartStopResult,
    /// One root-free interpreter compatibility result build.
    CompatibilityBuild,
    /// One runtime debugger event envelope awaiting deferred delivery.
    RuntimeDebuggerNotify,
    /// Completed native regex work awaiting ordinary `re:grun/3` entry.
    RegexGlobalTrap,
    /// One loaded local closure awaiting resident construction.
    MakeFun3,
    /// One `put_list` or `put_tuple` result awaiting resident construction.
    DataConstruction,
    /// One rooted binary-match result awaiting atomic resident construction.
    BinaryMatch,
    /// DREAM's resident `release_handler:install_release/1,2` mismatch result.
    ReleaseInstallMismatch,
    /// DREAM's resident debugger breakpoint compatibility verdict.
    ErlDebuggerBreakpointVerdict,
    /// Argument-list build for an interpreted-module debugger reroute.
    ErlDebuggerRerouteArgs,
}

impl ResidentBifTarget {
    /// Inspectable module, function, and arity triple for non-stateless resident targets.
    #[must_use]
    pub fn inspected_mfa(&self) -> Option<(&'static str, &'static str, usize)> {
        match self {
            Self::InitGetArgument => Some(("init", "get_argument", 1)),
            Self::InitConfigFd { set: false } => Some(("init", "get_configfd", 1)),
            Self::InitConfigFd { set: true } => Some(("init", "set_configfd", 2)),
            Self::CodeAtomicLoad => Some(("code", "atomic_load", 1)),
            Self::RegexGlobalTrap => Some(("re", "grun", 3)),
            Self::SystemInfoSequentialTracer => Some(("erlang", "system_info", 1)),
            Self::SystemLoggerSwap => Some(("erlang", "system_flag", 2)),
            Self::NetKernelStartStopResult => Some(("net_kernel", "stop", 0)),
            Self::ErlDebuggerBreakpointVerdict => Some(("erl_debugger", "breakpoint", 3)),
            _ => None,
        }
    }
}

/// Failure to preserve one selected stateless-BIF transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentStatelessBifFailure {
    /// The request no longer names the resident holder that reserved it.
    #[error("stale stateless BIF request")]
    StaleRequest,
    /// The process consumed every nonwrapping request generation.
    #[error("stateless BIF generation exhausted")]
    GenerationExhausted,
    /// The complete argument and result holder could not be reserved.
    #[error("stateless BIF holder allocation failed")]
    HolderAllocation,
    /// An operand or activated literal does not belong to the exact owner.
    #[error("stateless BIF operand does not belong to its execution owner")]
    ForeignOperand,
    /// The destination register cannot be reserved before dispatch.
    #[error("stateless BIF destination reservation failed")]
    DestinationReservation,
    /// The complete running root inventory could not be admitted.
    #[error("stateless BIF root inventory admission failed")]
    RootInventory,
    /// Activated literals could not be installed into the ordered cohort.
    #[error("stateless BIF literal installation failed")]
    LiteralInstall,
    /// A process-dictionary registration reached an invalid opcode route.
    #[error("process-dictionary BIF has an invalid resident dispatch route")]
    InvalidProcessDictionaryRoute,
    /// Process-dictionary result planning or build storage could not be reserved.
    #[error("process-dictionary result build allocation failed")]
    ProcessDictionaryBuildAllocation,
    /// Cost evaluation or native body dispatch violated its contract.
    #[error("stateless BIF callback dispatch failed")]
    Dispatch,
    /// This debugger stop has no authored visible register context yet.
    #[error("debugger execution context is unavailable")]
    DebuggerContextUnavailable,
    /// The staged return or exception could not be installed atomically.
    #[error("stateless BIF terminal installation failed")]
    TerminalInstall,
    /// A yielding recipe rejected the exact argument cohort.
    #[error("stateless BIF yielding admission failed")]
    YieldingAdmission,
}

/// Move-only selected stateless-BIF request consumed under the withdrawn slot.
#[doc(hidden)]
#[must_use = "a resident stateless BIF request must publish or terminate"]
pub struct ResidentStatelessBifRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) target: ResidentBifTarget,
    pub(crate) site: ResidentStatelessBifSite,
    pub(crate) destination: Register,
    pub(crate) fail: Label,
    pub(crate) tail: bool,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) activated: Box<[ResidentActivatedOperandCoordinate]>,
    pub(crate) literal_slots: Box<[usize]>,
    pub(crate) inline_admission: Option<ResidentStatelessBifInlineAdmission>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

/// Original request after its argument admission has moved into the holder.
/// This packet contains only code ownership and scalar operand coordinates.
#[doc(hidden)]
pub struct PublishedStatelessBifRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) target: ResidentBifTarget,
    pub(crate) site: ResidentStatelessBifSite,
    pub(crate) destination: Register,
    pub(crate) fail: Label,
    pub(crate) tail: bool,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) activated: Box<[ResidentActivatedOperandCoordinate]>,
    pub(crate) literal_slots: Box<[usize]>,
}

impl core::fmt::Debug for PublishedStatelessBifRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PublishedStatelessBifRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("target", &self.target)
            .field("site", &self.site)
            .field("destination", &self.destination)
            .field("fail", &self.fail)
            .field("tail", &self.tail)
            .finish_non_exhaustive()
    }
}

impl PublishedStatelessBifRequest {
    pub(crate) fn retain(request: ResidentStatelessBifRequest) -> Self {
        let ResidentStatelessBifRequest {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
            inline_admission,
            _thread_bound: _,
        } = request;
        assert!(
            inline_admission.is_none(),
            "published request has no private argument admission"
        );
        Self {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
        }
    }

    #[doc(hidden)]
    pub fn restore(self) -> ResidentStatelessBifRequest {
        let Self {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
        } = self;
        ResidentStatelessBifRequest {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
            inline_admission: None,
            _thread_bound: core::marker::PhantomData,
        }
    }

    // This audit deliberately checks the exact owned scalar container types,
    // rather than accepting a coerced slice that could hide a new root role.
    #[allow(clippy::borrowed_box)]
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
        } = self;
        let _: &core::num::NonZeroU64 = generation;
        let _: &usize = resume_ip;
        let _: &ResidentBifTarget = target;
        let _: &ResidentStatelessBifSite = site;
        let _: &Register = destination;
        let _: &Label = fail;
        let _: &bool = tail;
        let _: &ExecutionModuleDispatchBorrow = owner;
        let _: &Box<[ResidentActivatedOperandCoordinate]> = activated;
        let _: &Box<[usize]> = literal_slots;
    }
}

/// Pre-effect resources for an ordinary non-tail CallExt callback.
///
/// Its argument words remain nil placeholders while the request is local to
/// the withdrawn instruction. The process X prefix remains the sole moving
/// root source until the admission is either published or discarded.
pub(crate) struct ResidentStatelessBifInlineAdmission {
    pub(crate) owner: ResidentStatelessBifOwner,
    pub(crate) retirement: StatelessRetirement,
    pub(crate) arguments: Box<[ProcessWord]>,
    pub(crate) trace_session_retirement:
        Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    pub(crate) retirement_incident: Option<Box<dyn core::any::Any + Send>>,
}

impl core::fmt::Debug for ResidentStatelessBifRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentStatelessBifRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("target", &self.target)
            .field("site", &self.site)
            .field("destination", &self.destination)
            .field("fail", &self.fail)
            .field("tail", &self.tail)
            .finish_non_exhaustive()
    }
}

impl ResidentStatelessBifRequest {
    /// Opcode site whose current frame may already be the private NIF stub.
    #[must_use]
    pub const fn site(&self) -> ResidentStatelessBifSite {
        self.site
    }

    /// Whether an accepted user raise follows a dynamic tail-call entry.
    ///
    /// The retained real opcode owns this distinction. Direct error/1 calls
    /// retain their raise-site frame, while apply and call_fun tail entries
    /// have discarded the caller before the selected function executes.
    #[must_use]
    pub fn user_raise_omits_caller(&self) -> bool {
        if !self.tail {
            return false;
        }
        match self.owner.module().instructions.get(self.resume_ip) {
            Some(
                Instruction::ApplyLast { .. }
                | Instruction::CallFunLast { .. }
                | Instruction::CallFun2Last { .. },
            ) => true,
            Some(Instruction::CallExtOnly { dest, .. }) => {
                self.owner.atom(dest.module).atom().as_str() == "erlang"
                    && self.owner.atom(dest.function).atom().as_str() == "apply"
                    && matches!(dest.arity, 2 | 3)
            }
            _ => false,
        }
    }

    /// Exact stateless target selected by the interpreter route.
    #[must_use]
    pub const fn target(&self) -> ResidentBifTarget {
        self.target
    }

    /// Prepare the exact literal coordinate cohort under the run lease.
    ///
    /// # Errors
    ///
    /// Reports storage refusal or rejected activated-image coordinates under
    /// the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        prepare_resident_module_literal_batch(
            &self.owner,
            None,
            self.activated.iter().copied(),
            lease,
        )
    }

    /// Borrow one original activated literal role from this exact request.
    ///
    /// # Errors
    /// Reports an invalid ordinal or original activated-image coordinate.
    #[doc(hidden)]
    pub fn literal_selection(
        &self,
        index: usize,
    ) -> Result<ActivatedModuleLiteralSelection<'_>, ModuleLiteralValueBatchPreparationRejection>
    {
        let coordinate = self
            .activated
            .get(index)
            .ok_or(ModuleLiteralValueBatchPreparationRejection::InvalidRole)?;
        let ResidentActivatedOperandCoordinate::Literal {
            owner: ResidentActivatedOperandOwner::Execution,
            value,
        } = coordinate
        else {
            return Err(ModuleLiteralValueBatchPreparationRejection::InvalidRole);
        };
        self.owner
            .activated_module()
            .operand(value)
            .map(|operand| operand.into_selection())
            .map_err(|_| ModuleLiteralValueBatchPreparationRejection::InvalidRole)
    }

    /// Ordered argument ordinals filled by the activated literal cohort.
    #[must_use]
    pub fn literal_slots(&self) -> &[usize] {
        &self.literal_slots
    }

    /// Whether this opcode route turns a BIF exception into a guard branch.
    #[must_use]
    pub fn has_failure_branch(&self) -> bool {
        self.fail != Label::NO_FAIL
    }
}

pub(crate) enum ResidentStatelessBifTerminal {
    Return,
    GuardFailed,
    Exception,
    Trap(dreamvm_error::TrapFuture),
    Yielding(dreamvm_error::YieldingBifStart),
    MailboxAwait,
}

/// Cancel-only notification ownership withdrawn before its resident lease ends.
/// Detached sources and an inert suspended session retire after the lease;
/// no session word is read or resumed from this receipt.
#[doc(hidden)]
pub struct ResidentInitNotificationRetirement {
    pub(crate) source: Option<OwnedTerm>,
    pub(crate) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
}

pub(crate) struct ResidentInitNotification {
    pub(crate) gate: Arc<InitStartedGate>,
    pub(crate) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    pub(crate) source: Option<dreamvm_term::OwnedTerm>,
}

pub(crate) struct ResidentStatelessBifCohort {
    pub(crate) trace_session_retirement:
        Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    pub(crate) retirement_incident: Option<Box<dyn core::any::Any + Send>>,
    pub(crate) retirement: Option<StatelessRetirement>,
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) target: ResidentBifTarget,
    pub(crate) site: ResidentStatelessBifSite,
    pub(crate) destination: Register,
    pub(crate) fail: Label,
    pub(crate) tail: bool,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) arguments: Box<[ProcessWord]>,
    /// Exact OTP X-prefix published if this retained call traps. Inline
    /// `gc_bif` sources may carry a live-plus-trap-register count.
    pub(crate) saved_otp_argument_register_count_on_trap: Option<usize>,
    pub(crate) literals_ready: bool,
    /// The original opcode debit remains paid while this same source settles.
    pub(crate) opcode_paid: bool,
    /// Original unpublished callback packet, retained only across a budget stop.
    pub(crate) prebody_request: Option<PublishedStatelessBifRequest>,
    pub(crate) init_get_argument: Option<InitGetArgumentAnswer>,
    pub(crate) config_fd: Option<selected_config_fd::ConfigFdCallOwner>,
    pub(crate) code_atomic_load: Option<selected_atomic_load::AtomicLoadCallOwner>,
    pub(crate) remote_flag: Option<selected_process_flag::RemoteFlagInputsOwner>,
    pub(crate) system_info_sequential_tracer: Option<SystemInfoSequentialTracerAnswer>,
    pub(crate) system_logger_next:
        Option<dreamvm_bif_erlang::vm_registries::SystemLoggerDestination>,
    pub(crate) net_kernel_result: Option<NetKernelResultAnswer>,
    pub(crate) compatibility_build: Option<ResidentCompatibilityBuildAnswer>,
    pub(crate) init_notification: Option<ResidentInitNotification>,
    pub(crate) runtime_debugger_notify: Option<RuntimeDebuggerNotifyAnswer>,
    pub(crate) make_fun3: Option<ResidentMakeFun3Answer>,
    pub(crate) data_construction: Option<ResidentDataConstructionAnswer>,
    pub(crate) binary_match: Option<ResidentBinaryMatchAnswer>,
    pub(crate) erl_debugger_breakpoint: Option<ErlDebuggerBreakpointVerdict>,
    pub(crate) result: ProcessWord,
    pub(crate) exception: Option<ResidentException>,
    pub(crate) terminal: Option<ResidentStatelessBifTerminal>,
    pub(crate) once_terminal: Option<ResidentStatelessBifOnceTerminal>,
}

/// One callback-complete terminal retained across destination inventory retry.
///
/// The exact counters rows and `erlang:map_size/1` badmap path are the sole
/// producers. Every variant is either a portable semantic plan or a scalar
/// decision and therefore contributes no process execution roots. In
/// particular, transaction-local [`RegionSetPinnedTerm`] values are forbidden
/// here because they cannot survive a collection boundary. The badmap marker
/// re-pins the holder's already-rooted argument for each settlement attempt.
#[doc(hidden)]
pub enum ResidentStatelessBifOnceTerminal {
    RootlessBuild(PreparedTermBuildPlan),
    Exception(ExceptionSpec),
    MapSizeBadmap,
}

impl ResidentStatelessBifOnceTerminal {
    pub(crate) const fn execution_root_count(&self) -> usize {
        match self {
            Self::RootlessBuild(_) | Self::Exception(_) | Self::MapSizeBadmap => 0,
        }
    }

    pub(crate) fn visit_execution_roots_mut(&mut self) {
        match self {
            Self::RootlessBuild(_) | Self::Exception(_) | Self::MapSizeBadmap => {}
        }
    }

    #[cfg(feature = "test-observability")]
    fn test_zero_root_contract(&mut self) -> usize {
        self.visit_execution_roots_mut();
        self.execution_root_count()
    }
}

/// Allocation-free coordinate for a validated selected stateless-BIF holder.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PreparedResidentStatelessBifTarget {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Call-local lexical argument backend over the exact resident holder.
#[doc(hidden)]
pub struct ResidentStatelessBifTermBackend<'call, 'heap> {
    pub(crate) arguments: &'call [ProcessWord],
    pub(crate) scope: std::cell::RefCell<&'call mut dreamvm_gc::ProcessTermScope<'heap>>,
}

impl TermScopeBackend for ResidentStatelessBifTermBackend<'_, '_> {
    fn argument_count(&self) -> usize {
        self.arguments.len()
    }

    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let word = self
            .arguments
            .get(index)
            .copied()
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.arguments.len(),
            })?;
        self.scope
            .borrow_mut()
            .with_term_ref(word, |value| visitor.visit(value))
            .map_err(BifArgAccessRejection::Resident)
    }

    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let left_word =
            self.arguments
                .get(left)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: self.arguments.len(),
                })?;
        let right_word =
            self.arguments
                .get(right)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: right,
                    len: self.arguments.len(),
                })?;
        self.scope
            .borrow_mut()
            .with_term_ref_pair(left_word, right_word, |left, right| {
                visitor.visit(left, right);
            })
            .map_err(BifArgAccessRejection::Resident)
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        let word = self
            .arguments
            .get(index)
            .copied()
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.arguments.len(),
            })?;
        self.scope
            .borrow_mut()
            .with_term_ref(word, |value| {
                value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
            })
            .map_err(BifArgAccessRejection::Resident)?
            .map_err(BifArgAccessRejection::Projection)
    }
}

/// Synchronous terminal recipe staged by one selected BIF body.
#[doc(hidden)]
pub enum ResidentStatelessBifStagedTerminal {
    /// Take the opcode's exact failure label without constructing an exception.
    GuardFailed,
    /// Return one exact argument ordinal.
    ReturnArgument(usize),
    /// Return one call-local pinned resident value.
    ReturnTerm(RegionSetPinnedTerm),
    /// Return one canonical atom through an owner-local immediate terminal.
    ReturnAtom(erly_symbols::Atom),
    /// Return one projected small integer through the current owner scope.
    ReturnSmall(i64),
    /// Return the original current process PID through its actual owner scope.
    ReturnCurrentPid,
    /// Return projected nil through the current owner scope.
    ReturnNil,
    /// Construct a value over selected arguments and retained pins.
    ReturnBuild {
        /// Argument ordinals in local semantic-plan order.
        arguments: ResidentBuildArgumentSelection,
        /// Retained-pin ordinals following the argument roots.
        pins: Box<[usize]>,
        /// Destination-scoped semantic build plan.
        plan: PreparedTermBuildPlan,
    },
    /// Intact cursor recipe awaiting complete-root capacity service.
    ReturnYoungCursor(Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>),
    /// Source-free aligned ETF bytes awaiting the existing cursor writer.
    ReturnEtfDecode {
        input: dreamvm_term::RegionSetBinaryInput,
        options: dreamvm_error::YieldingEtfDecodeOptions,
        has_options: bool,
    },
    /// Original tail miss with its resolved recipe and exact transient roots.
    ReturnPreparedBuild(dreamvm_gc::PreparedProcessRegionTermTailBuild),
    /// Install one named resident exception terminal.
    Exception {
        /// Named selected exception shape.
        spec: ExceptionSpec,
        /// Optional value pin for a case-clause, badmap, or pg-locality error.
        value: Option<RegionSetPinnedTerm>,
    },
    /// Original user raise with no synthetic BIF frame.
    UserRaise {
        /// OTP exception class.
        class: dreamvm_error::Class,
        /// Original reason argument ordinal.
        reason_argument: usize,
        /// Caller frame Args ordinal, only when its term is cons or nil.
        top_frame_args_argument: Option<usize>,
        /// Retained pin ordinal of the last valid EEP-54 map.
        error_info_pin: Option<usize>,
        /// Whether OTP set `EXF_ARGLIST` for this call.
        has_arglist: bool,
    },
}

pub(crate) type TraceSessionSourceSlots<'a> = (
    &'a mut Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    &'a mut Option<Box<dyn core::any::Any + Send>>,
);

pub(crate) struct ResidentStatelessBifCallBackend<'call, 'sender> {
    pub(crate) current_pid: Option<&'call Pid>,
    socket_registry_sender: Option<&'sender mut dyn dreamvm_bif_traits::NativeSocketRegistrySender>,
    pub(crate) direct_retirement: Option<&'call mut Option<ResidentCodeMutationRetirementOwner>>,
    trace_session_retirement:
        Option<&'call mut Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>>,
    retirement_incident: Option<&'call mut Option<Box<dyn core::any::Any + Send>>>,
    pub(crate) retained_pins: Vec<Option<RegionSetPinnedTerm>>,
    pub(crate) terminal: Option<ResidentStatelessBifStagedTerminal>,
    pub(crate) direct_fixed_atoms: bool,
    pub(crate) reductions_remaining: u32,
    prepared_fixed_atom: Option<erly_symbols::Atom>,
    next_handle_slot: usize,
    pub(crate) allow_young_cursor: bool,
    pub(crate) young_cursor_writer: Option<Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>>,
}

impl<'call, 'sender> ResidentStatelessBifCallBackend<'call, 'sender> {
    pub(crate) fn new(direct_fixed_atoms: bool) -> Self {
        Self {
            current_pid: None,
            socket_registry_sender: None,
            direct_retirement: None,
            trace_session_retirement: None,
            retirement_incident: None,
            retained_pins: Vec::new(),
            terminal: None,
            direct_fixed_atoms,
            reductions_remaining: 0,
            prepared_fixed_atom: None,
            next_handle_slot: 0,
            allow_young_cursor: false,
            young_cursor_writer: None,
        }
    }

    pub(crate) fn with_prepared_fixed_atom(
        prepared_fixed_atom: Option<erly_symbols::Atom>,
        retirement_incident: &'call mut Option<Box<dyn core::any::Any + Send>>,
        trace_session_retirement: &'call mut Vec<
            dreamvm_trace::registry::SelectedTraceSessionRetirementSource,
        >,
    ) -> Self {
        Self {
            current_pid: None,
            socket_registry_sender: None,
            direct_retirement: None,
            trace_session_retirement: Some(trace_session_retirement),
            retirement_incident: Some(retirement_incident),
            retained_pins: Vec::new(),
            terminal: None,
            direct_fixed_atoms: false,
            reductions_remaining: 0,
            prepared_fixed_atom,
            next_handle_slot: 0,
            allow_young_cursor: false,
            young_cursor_writer: None,
        }
    }
}

impl ResidentStatelessBifCallBackend<'_, '_> {
    fn direct_trace_sources_mut(&mut self) -> Option<TraceSessionSourceSlots<'_>> {
        match self.direct_retirement.as_deref_mut()?.as_deref_mut()? {
            ResidentCodeMutationRetirement::Stateless(sources) => Some(sources.trace_sources_mut()),
            ResidentCodeMutationRetirement::TraceCleanup(sources) => {
                Some(sources.stateless.as_mut()?.trace_sources_mut())
            }
            _ => None,
        }
    }
}

impl NativeCallBackend for ResidentStatelessBifCallBackend<'_, '_> {
    fn reductions_remaining(&self) -> u32 {
        self.reductions_remaining
    }

    fn install_return_etf_decode(
        &mut self,
        input: dreamvm_term::RegionSetBinaryInput,
        options: dreamvm_error::YieldingEtfDecodeOptions,
        has_options: bool,
    ) -> bool {
        if self.terminal.is_some() || self.young_cursor_writer.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnEtfDecode {
            input,
            options,
            has_options,
        });
        true
    }

    fn supports_young_cursor(&self) -> bool {
        self.allow_young_cursor && self.terminal.is_none() && self.young_cursor_writer.is_none()
    }

    fn install_return_young_cursor(
        &mut self,
        writer: Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>,
    ) -> bool {
        if !self.supports_young_cursor() {
            return false;
        }
        self.young_cursor_writer = Some(writer);
        true
    }

    fn socket_registry_sender(
        &mut self,
    ) -> Option<&mut dyn dreamvm_bif_traits::NativeSocketRegistrySender> {
        match self.socket_registry_sender.as_mut() {
            Some(sender) => Some(&mut **sender),
            None => None,
        }
    }

    fn prepare_trace_session_retirements(
        &mut self,
        count: usize,
    ) -> Result<(), NativeCallBackendRejection> {
        if self.trace_session_retirement.is_none() {
            let slot = self
                .direct_retirement
                .as_deref_mut()
                .ok_or(NativeCallBackendRejection::Invariant)?;
            if matches!(
                slot.as_deref(),
                Some(ResidentCodeMutationRetirement::Stateless(_))
            ) || matches!(slot.as_deref(), Some(ResidentCodeMutationRetirement::TraceCleanup(sources)) if sources.stateless.is_some())
            {
                return Err(NativeCallBackendRejection::Invariant);
            }
            let sources = StatelessRetirement::try_admit_trace_sources()?;
            // Install before the body can acquire an owner. Unwind therefore
            // leaves the source in the existing postlease retirement slot.
            let mut combined = ResidentTraceRetirement::empty();
            if let Some(previous) = slot.take() {
                combined.absorb(previous.into_inner());
            }
            combined.absorb(ResidentCodeMutationRetirement::Stateless(sources));
            *slot = Some(ResidentCodeMutationRetirementOwner::new_boxed(
                ResidentCodeMutationRetirement::TraceCleanup(combined),
            ));
        }
        let rows = if self.trace_session_retirement.is_some() {
            self.trace_session_retirement
                .as_deref_mut()
                .expect("existing cohort")
        } else {
            self.direct_trace_sources_mut()
                .ok_or(NativeCallBackendRejection::Invariant)?
                .0
        };
        if !rows.is_empty() {
            return Err(NativeCallBackendRejection::Invariant);
        }
        rows.try_reserve_exact(count)
            .map_err(|_| NativeCallBackendRejection::Allocation)?;
        rows.resize_with(count, Default::default);
        self.next_handle_slot = 0;
        Ok(())
    }

    fn retain_trace_session_handle_with(
        &mut self,
        resolve: &mut dyn FnMut() -> Option<
            std::sync::Arc<dreamvm_trace::registry::SelectedTraceSessionHandle>,
        >,
    ) -> Result<(), NativeCallBackendRejection> {
        let next_handle_slot = self.next_handle_slot;
        let rows = if self.trace_session_retirement.is_some() {
            self.trace_session_retirement
                .as_deref_mut()
                .expect("existing cohort")
        } else {
            self.direct_trace_sources_mut()
                .ok_or(NativeCallBackendRejection::Invariant)?
                .0
        };
        let slot = rows
            .get_mut(next_handle_slot)
            .ok_or(NativeCallBackendRejection::Invariant)?;
        if slot.handle.is_some() {
            return Err(NativeCallBackendRejection::Invariant);
        }
        let handle = resolve();
        if handle.is_some() {
            slot.handle = handle;
            self.next_handle_slot += 1;
        }
        Ok(())
    }

    fn retain_trace_session_retirement_with(
        &mut self,
        remove: &mut dyn FnMut() -> Option<dreamvm_trace::registry::TraceRegistry>,
    ) -> Result<(), NativeCallBackendRejection> {
        let rows = if self.trace_session_retirement.is_some() {
            self.trace_session_retirement
                .as_deref_mut()
                .expect("existing cohort")
        } else {
            self.direct_trace_sources_mut()
                .ok_or(NativeCallBackendRejection::Invariant)?
                .0
        };
        let slot = rows
            .iter_mut()
            .find(|source| source.registry.is_none())
            .ok_or(NativeCallBackendRejection::Invariant)?;
        slot.registry = remove();
        Ok(())
    }

    fn retain_retirement_incident(
        &mut self,
        incident: Box<dyn core::any::Any + Send>,
    ) -> Result<(), dreamvm_bif_traits::NativeCallRetirementIncidentRejection> {
        use dreamvm_bif_traits::NativeCallRetirementIncidentRejection as Rejection;
        let slot = if self.retirement_incident.is_some() {
            self.retirement_incident
                .as_deref_mut()
                .expect("existing cohort")
        } else if let Some((_, slot)) = self.direct_trace_sources_mut() {
            slot
        } else {
            return Err(Rejection::Unsupported(incident));
        };
        if slot.is_some() {
            return Err(Rejection::AlreadyRetained(incident));
        }
        *slot = Some(incident);
        Ok(())
    }

    fn retain_pin(
        &mut self,
        value: RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        let ordinal = self.retained_pins.len();
        self.retained_pins
            .try_reserve(1)
            .map_err(|_| NativeCallBackendRejection::Allocation)?;
        self.retained_pins.push(Some(value));
        Ok(ordinal)
    }

    fn install_return_argument(&mut self, index: usize) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnArgument(index));
        true
    }

    fn install_return_term(&mut self, value: RegionSetPinnedTerm) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnTerm(value));
        true
    }

    fn install_return_small(&mut self, value: i64) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnSmall(value));
        true
    }

    fn install_return_current_pid(&mut self, value: &Pid) -> bool {
        if self.terminal.is_some()
            || !self
                .current_pid
                .is_some_and(|current| current.same_internal_identity(value))
        {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnCurrentPid);
        true
    }

    fn install_return_nil(&mut self) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnNil);
        true
    }

    fn install_return_atom(&mut self, value: erly_symbols::Atom) -> Result<(), erly_symbols::Atom> {
        if !self.direct_fixed_atoms || self.terminal.is_some() {
            return Err(value);
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnAtom(value));
        Ok(())
    }

    fn install_prepared_return_atom(&mut self, value: erly_symbols::Atom) -> bool {
        if self.prepared_fixed_atom.as_ref() != Some(&value) || self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnAtom(value));
        true
    }

    fn install_prepared_return_atom_ref(&mut self, value: &erly_symbols::Atom) -> bool {
        if self.prepared_fixed_atom.as_ref() != Some(value) || self.terminal.is_some() {
            return false;
        }
        let atom = self
            .prepared_fixed_atom
            .take()
            .expect("the exact fixed atom is prepared");
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnAtom(atom));
        true
    }

    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: Vec<usize>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        if self.terminal.is_some() {
            return Err(NativeCallBackendRejection::Invariant);
        }
        let mut owned_arguments = Vec::new();
        owned_arguments
            .try_reserve_exact(arguments.len())
            .map_err(|_| NativeCallBackendRejection::Allocation)?;
        owned_arguments.extend_from_slice(arguments);
        self.terminal = Some(ResidentStatelessBifStagedTerminal::ReturnBuild {
            arguments: owned_arguments.into_boxed_slice().into(),
            pins: pins.into_boxed_slice(),
            plan,
        });
        Ok(())
    }

    fn install_exception(
        &mut self,
        spec: ExceptionSpec,
        value: Option<RegionSetPinnedTerm>,
    ) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::Exception { spec, value });
        true
    }

    fn install_user_raise(
        &mut self,
        class: dreamvm_error::Class,
        reason_argument: usize,
        top_frame_args_argument: Option<usize>,
        error_info_pin: Option<usize>,
        has_arglist: bool,
    ) -> bool {
        if self.terminal.is_some() {
            return false;
        }
        self.terminal = Some(ResidentStatelessBifStagedTerminal::UserRaise {
            class,
            reason_argument,
            top_frame_args_argument,
            error_info_pin,
            has_arglist,
        });
        true
    }
}

/// Owned post-call work produced by exactly one selected body invocation.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "post-call settlement transfers its retained terminal without another allocation"
)]
pub enum ResidentStatelessBifInvocation {
    /// The optional provider was absent before any terminal or effect.
    NotHandled,
    /// One synchronous terminal and its still-private retained pins.
    Synchronous {
        /// Staged terminal recipe.
        terminal: ResidentStatelessBifStagedTerminal,
        /// Move-only call-local pins addressable by terminal ordinals.
        retained_pins: Vec<Option<RegionSetPinnedTerm>>,
    },
    /// Owned asynchronous completion future.
    Trap(dreamvm_error::TrapFuture),
    /// Process-owned yielding admission recipe.
    Yielding(dreamvm_error::YieldingBifStart),
    /// Process-owned native mailbox-await admission recipe.
    MailboxAwait(dreamvm_error::MailboxAwaitStart),
    /// Purpose-built process exception requiring the exact lexical arguments.
    ExitBuild(dreamvm_bif_traits::NativeExitBuild),
}

impl core::fmt::Debug for ResidentStatelessBifInvocation {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::NotHandled => "NotHandled",
            Self::Synchronous { .. } => "Synchronous",
            Self::Trap(_) => "Trap",
            Self::Yielding(_) => "Yielding",
            Self::MailboxAwait(_) => "MailboxAwait",
            Self::ExitBuild(_) => "ExitBuild",
        })
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn park_stateless_bif_prebody(
        &mut self,
        mut request: ResidentStatelessBifRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.publish_resident_stateless_bif_inline_admission(&mut request)?;
        self.validate_resident_stateless_bif_request(&request)?;
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("validated original callback holder");
        assert!(holder.prebody_request.is_none());
        assert!(request.inline_admission.is_none());
        // Publication retained the original complete argument cohort. Retain
        // this exact packet too, without reconstructing its target or source.
        holder.opcode_paid = true;
        holder.prebody_request = Some(PublishedStatelessBifRequest::retain(request));
        Ok(())
    }

    fn validated_stateless_bif_prebody(
        &self,
        owner: &ExecutionModuleOwner,
    ) -> Result<Option<&ResidentStatelessBifCohort>, ResidentStatelessBifFailure> {
        let Some(holder) = self.gates.resident_stateless_bif().as_ref() else {
            return Ok(None);
        };
        let Some(request) = holder.prebody_request.as_ref() else {
            return Ok(None);
        };
        if self.ip != request.resume_ip
            || !request.owner.same_owner(owner)
            || holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.target != request.target
            || holder.site != request.site
            || holder.destination != request.destination
            || holder.fail != request.fail
            || holder.tail != request.tail
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.terminal.is_some()
            || holder.exception.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(Some(holder))
    }

    // The external call owns its original arguments until successful return
    // settlement commits, including a ready return retained across Service.
    // Inline opcodes and compatibility recipes have different saved contexts.
    pub(crate) fn inspected_stateless_bif_call(
        &self,
    ) -> Result<Option<(ResidentBifTarget, &[ProcessWord])>, ResidentStatelessBifFailure> {
        let Some(owner) = self.dispatch_module.as_ref() else {
            return Ok(None);
        };
        let holder =
            if let Some(holder) = self.validated_stateless_bif_prebody(owner)? {
                holder
            } else {
                let Some(holder) = self.gates.resident_stateless_bif().as_ref() else {
                    return Ok(None);
                };
                if holder.terminal.as_ref().is_some_and(|terminal| {
                    !matches!(terminal, ResidentStatelessBifTerminal::Return)
                }) || holder.once_terminal.is_some()
                    || holder.exception.is_some()
                    || holder.resume_ip != self.ip
                    || !holder.owner.same_dispatch_owner(&owner.dispatch_borrow())
                {
                    return Ok(None);
                }
                holder
            };
        if !matches!(
            holder.site,
            ResidentStatelessBifSite::CallExt
                | ResidentStatelessBifSite::CallExtOnly
                | ResidentStatelessBifSite::TailApply
        ) {
            return Ok(None);
        }
        match holder.target {
            ResidentBifTarget::Stateless(bif) => {
                let entry = self
                    .bif_table
                    .as_ref()
                    .and_then(|table| table.entry_view(bif))
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                if holder.arguments.len() != entry.arity as usize {
                    return Err(ResidentStatelessBifFailure::StaleRequest);
                }
                Ok(Some((holder.target, &holder.arguments)))
            }
            other => {
                if let Some((_, _, arity)) = other.inspected_mfa() {
                    if holder.arguments.len() != arity {
                        return Err(ResidentStatelessBifFailure::StaleRequest);
                    }
                    Ok(Some((other, &holder.arguments)))
                } else {
                    Ok(None)
                }
            }
        }
    }

    pub(crate) fn take_stateless_bif_prebody(
        &mut self,
        owner: &ExecutionModuleOwner,
    ) -> Result<Option<ResidentStatelessBifRequest>, ResidentStatelessBifFailure> {
        if self.validated_stateless_bif_prebody(owner)?.is_none() {
            return Ok(None);
        }
        Ok(self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("validated original callback holder")
            .prebody_request
            .take()
            .map(PublishedStatelessBifRequest::restore))
    }

    pub(crate) fn validate_resident_stateless_bif_request(
        &self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.target != request.target
            || holder.site != request.site
            || holder.destination != request.destination
            || holder.fail != request.fail
            || holder.tail != request.tail
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.terminal.is_some()
            || holder.exception.is_some()
            || request
                .literal_slots
                .iter()
                .any(|index| *index >= self.resident_bif_argument_count(holder))
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(())
    }

    /// Validate a selected stateless-BIF request before materialization.
    #[doc(hidden)]
    pub fn prepare_resident_stateless_bif(
        &self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<PreparedResidentStatelessBifTarget, ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        Ok(PreparedResidentStatelessBifTarget {
            generation: request.generation,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Whether this exact request still has an external call body to invoke.
    /// Inline opcodes and already prepared terminals retain source settlement
    /// without establishing another call checkpoint.
    #[doc(hidden)]
    pub fn resident_stateless_bif_needs_call_allowance(
        &self,
        request: &ResidentStatelessBifRequest,
    ) -> bool {
        if request.site.is_inline() {
            return false;
        }
        // This packet still owns its original uninvoked input slab before
        // publication into the process holder.
        if request.inline_admission.is_some() {
            return true;
        }
        self.validate_resident_stateless_bif_request(request)
            .is_ok()
            && self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_some_and(|holder| holder.once_terminal.is_none())
    }

    /// Whether this exact holder already owns its activated-literal prefix.
    #[doc(hidden)]
    pub fn resident_stateless_bif_literals_ready(
        &self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(holder.literals_ready)
    }

    /// Publish the ordered activated literal cohort into its reserved slots.
    #[doc(hidden)]
    pub fn publish_resident_stateless_bif_literals(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        literal_slots: &[usize],
        results: dreamvm_gc::ProcessBuiltTermCohort,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || holder.literals_ready
            || results.len() != literal_slots.len()
            || literal_slots
                .iter()
                .any(|index| *index >= holder.arguments.len())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let mut results = results.into_values();
        let mut literal_area_admissions = dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
        for index in literal_slots.iter().copied() {
            let mut result = results
                .next()
                .expect("the admitted literal cohort matches its slots");
            let custody = result.take_literal_area_admission_custody();
            if literal_area_admissions.is_empty() {
                literal_area_admissions = custody;
            }
            result.publish_into(&mut holder.arguments[index]);
        }
        assert!(results.next().is_none());
        holder.literals_ready = true;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Retain one callback-complete counters terminal before settlement.
    ///
    /// Only zero-pin rootless builds and value-free exceptions can cross this
    /// boundary. Fixed-atom effects publish their already prepared execution
    /// word immediately and never park an atom identity here.
    #[doc(hidden)]
    pub fn install_resident_stateless_bif_once_terminal(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        terminal: ResidentStatelessBifStagedTerminal,
        retained_pins: Vec<Option<RegionSetPinnedTerm>>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || holder.once_terminal.is_some()
            || !holder.literals_ready
            || !retained_pins.is_empty()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let terminal = match terminal {
            ResidentStatelessBifStagedTerminal::ReturnBuild {
                arguments,
                pins,
                plan,
            } if arguments.is_empty() && pins.is_empty() => {
                ResidentStatelessBifOnceTerminal::RootlessBuild(plan)
            }
            ResidentStatelessBifStagedTerminal::Exception { spec, value: None } => {
                ResidentStatelessBifOnceTerminal::Exception(spec)
            }
            ResidentStatelessBifStagedTerminal::GuardFailed
            | ResidentStatelessBifStagedTerminal::ReturnArgument(_)
            | ResidentStatelessBifStagedTerminal::ReturnAtom(_)
            | ResidentStatelessBifStagedTerminal::ReturnTerm(_)
            | ResidentStatelessBifStagedTerminal::ReturnSmall(_)
            | ResidentStatelessBifStagedTerminal::ReturnCurrentPid
            | ResidentStatelessBifStagedTerminal::ReturnNil
            | ResidentStatelessBifStagedTerminal::ReturnBuild { .. }
            | ResidentStatelessBifStagedTerminal::ReturnYoungCursor(_)
            | ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(_)
            | ResidentStatelessBifStagedTerminal::ReturnEtfDecode { .. }
            | ResidentStatelessBifStagedTerminal::Exception { value: Some(_), .. }
            | ResidentStatelessBifStagedTerminal::UserRaise { .. } => {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        };
        holder.once_terminal = Some(terminal);
        Ok(())
    }

    /// Retain the exact `erlang:map_size/1` badmap decision for settlement.
    ///
    /// The transaction-local value pin proves the body selected the
    /// value-bearing terminal, then retires here. The holder's argument stays
    /// in the ordinary execution-root inventory and is freshly pinned for
    /// each later settlement attempt.
    #[doc(hidden)]
    pub fn install_resident_map_size_badmap_once_terminal(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        terminal: ResidentStatelessBifStagedTerminal,
        retained_pins: Vec<Option<RegionSetPinnedTerm>>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || holder.once_terminal.is_some()
            || !holder.literals_ready
            || holder.arguments.len() != 1
            || !retained_pins.is_empty()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        match terminal {
            ResidentStatelessBifStagedTerminal::Exception {
                spec: ExceptionSpec::Badmap,
                value: Some(_value),
            } => {}
            ResidentStatelessBifStagedTerminal::GuardFailed
            | ResidentStatelessBifStagedTerminal::ReturnArgument(_)
            | ResidentStatelessBifStagedTerminal::ReturnTerm(_)
            | ResidentStatelessBifStagedTerminal::ReturnSmall(_)
            | ResidentStatelessBifStagedTerminal::ReturnCurrentPid
            | ResidentStatelessBifStagedTerminal::ReturnNil
            | ResidentStatelessBifStagedTerminal::ReturnAtom(_)
            | ResidentStatelessBifStagedTerminal::ReturnBuild { .. }
            | ResidentStatelessBifStagedTerminal::ReturnYoungCursor(_)
            | ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(_)
            | ResidentStatelessBifStagedTerminal::ReturnEtfDecode { .. }
            | ResidentStatelessBifStagedTerminal::Exception { .. }
            | ResidentStatelessBifStagedTerminal::UserRaise { .. } => {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        }
        holder.once_terminal = Some(ResidentStatelessBifOnceTerminal::MapSizeBadmap);
        Ok(())
    }

    /// Withdraw one callback-complete terminal for an exact settlement try.
    #[doc(hidden)]
    pub fn take_resident_stateless_bif_once_terminal(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<Option<ResidentStatelessBifOnceTerminal>, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(holder.once_terminal.take())
    }

    /// Exercise the exact zero-root contract of one retained once-only
    /// terminal without exposing its plan or exception authority.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_resident_stateless_bif_once_terminal_root_count(&mut self) -> Option<usize> {
        self.gates
            .resident_stateless_bif_mut()
            .as_mut()?
            .once_terminal
            .as_mut()
            .map(ResidentStatelessBifOnceTerminal::test_zero_root_contract)
    }

    /// Observe the exact rooted argument retained by a map-size badmap marker.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_resident_map_size_badmap_argument_root_count(&self) -> Option<usize> {
        let holder = self.gates.resident_stateless_bif().as_ref()?;
        matches!(
            holder.once_terminal,
            Some(ResidentStatelessBifOnceTerminal::MapSizeBadmap)
        )
        .then_some(holder.arguments.len())
    }

    /// Restore an unchanged portable terminal after prepublication refusal.
    #[doc(hidden)]
    pub fn restore_resident_stateless_bif_once_terminal(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        terminal: ResidentStatelessBifOnceTerminal,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || holder.once_terminal.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.once_terminal = Some(terminal);
        Ok(())
    }

    /// Lend the exact ordered holder through its lexical term backend.
    #[doc(hidden)]
    pub fn resident_stateless_bif_term_backend<'call, 'heap>(
        &'call mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &'call mut dreamvm_gc::ProcessTermScope<'heap>,
    ) -> Result<ResidentStatelessBifTermBackend<'call, 'heap>, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(ResidentStatelessBifTermBackend {
            arguments: &holder.arguments,
            scope: std::cell::RefCell::new(scope),
        })
    }

    /// Validate and charge the selected `erlang:raise/3` row before its
    /// inventory-only body can run. The exact arguments remain in the holder.
    #[doc(hidden)]
    pub fn decide_resident_raise_3(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        bif: BifRef,
    ) -> Result<dreamvm_bif_erlang::SelectedRaise3Decision, ResidentStatelessBifFailure> {
        let Self { gates, fcalls, .. } = self;
        let holder = gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.target != ResidentBifTarget::Stateless(bif)
            || holder.arguments.len() != 3
            || holder.terminal.is_some()
            || holder.once_terminal.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let backend = ResidentStatelessBifTermBackend {
            arguments: &holder.arguments,
            scope: std::cell::RefCell::new(scope),
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        let cost = table
            .reduction_cost(bif, args)
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
        let decision = dreamvm_bif_erlang::selected_raise_3_decision(args);
        if matches!(
            decision,
            dreamvm_bif_erlang::SelectedRaise3Decision::StorageFault
        ) {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let scaled = cost
            .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
            .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0)
            .min(i32::MAX as u32) as i32;
        *fcalls = fcalls.saturating_sub(scaled);
        Ok(decision)
    }

    /// Prepare OTP's supplied-trace cap and legacy-frame normalization while
    /// the original trace is still a complete resident holder root.
    #[doc(hidden)]
    pub fn prepare_resident_raise_3_trace(
        &self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        frame_count: usize,
        has_legacy_frames: bool,
        backtrace_depth: usize,
    ) -> Result<
        Option<dreamvm_gc::PreparedProvidedStacktraceNormalization>,
        ResidentStatelessBifFailure,
    > {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.arguments.len() != 3
            || holder.terminal.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        scope
            .prepare_provided_stacktrace_normalization(
                holder.arguments[2],
                frame_count,
                has_legacy_frames,
                backtrace_depth,
            )
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Publish a validated re-raise with the supplied reason and exact or
    /// normalized trace. Both roles enter the existing exception root holder.
    #[doc(hidden)]
    pub fn finish_resident_raise_3(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        class: dreamvm_error::Class,
        mut normalized_trace: Option<dreamvm_gc::ProcessBuiltTerm>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.arguments.len() != 3
            || holder.fail != Label::NO_FAIL
            || holder.terminal.is_some()
            || holder.exception.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let mut roles = [self.nil_word; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        roles[0] = holder.arguments[1];
        roles[1] = holder.arguments[2];
        let literal_area_admissions = normalized_trace
            .as_mut()
            .map(dreamvm_gc::ProcessBuiltTerm::take_literal_area_admission_custody);
        if let Some(built) = normalized_trace {
            built.publish_into(&mut roles[1]);
        }
        let metadata = ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace(class);
        holder.exception = Some(metadata.finish_installed(roles, self.nil_word));
        holder.terminal = Some(ResidentStatelessBifTerminal::Exception);
        drop(literal_area_admissions);
        Ok(())
    }

    /// Evaluate cost and invoke one selected body over the same lexical args.
    ///
    /// The holder and reduction counter are split as disjoint process fields,
    /// so the exact BifArgs remains live across the mandatory precharge and
    /// body call. The body is invoked once; the returned package contains only
    /// owned settlement work.
    #[doc(hidden)]
    pub fn invoke_resident_stateless_bif(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        prepared_fixed_atom: Option<erly_symbols::Atom>,
    ) -> Result<ResidentStatelessBifInvocation, ResidentStatelessBifFailure> {
        self.invoke_resident_stateless_bif_with_registry_sender(
            target,
            scope,
            table,
            prepared_fixed_atom,
            None,
        )
    }

    /// Invoke the original body with its source-free socket lifecycle producer.
    #[doc(hidden)]
    pub fn invoke_resident_stateless_bif_with_registry_sender(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        prepared_fixed_atom: Option<erly_symbols::Atom>,
        socket_registry_sender: Option<&mut dyn dreamvm_bif_traits::NativeSocketRegistrySender>,
    ) -> Result<ResidentStatelessBifInvocation, ResidentStatelessBifFailure> {
        let Self { gates, fcalls, .. } = self;
        let holder = gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let holder: &mut ResidentStatelessBifCohort = holder;
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || holder.once_terminal.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }

        if matches!(holder.target, ResidentBifTarget::InitConfigFd { .. }) {
            if !holder
                .config_fd
                .as_ref()
                .is_some_and(|call| call.system_limit)
            {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            return Ok(ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::Exception {
                    spec: dreamvm_bif_traits::ExceptionSpec::SystemLimit,
                    value: None,
                },
                retained_pins: Vec::new(),
            });
        }

        if matches!(
            holder.target,
            ResidentBifTarget::InitGetArgument
                | ResidentBifTarget::SystemInfoSequentialTracer
                | ResidentBifTarget::NetKernelStartStopResult
                | ResidentBifTarget::CompatibilityBuild
                | ResidentBifTarget::RuntimeDebuggerNotify
                | ResidentBifTarget::MakeFun3
                | ResidentBifTarget::DataConstruction
                | ResidentBifTarget::BinaryMatch
                | ResidentBifTarget::ReleaseInstallMismatch
                | ResidentBifTarget::ErlDebuggerBreakpointVerdict
                | ResidentBifTarget::ErlDebuggerRerouteArgs
        ) {
            let (arguments, plan) = match holder.target {
                ResidentBifTarget::InitGetArgument => (
                    ResidentBuildArgumentSelection::Explicit(Box::new([])),
                    holder
                        .init_get_argument
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                ),
                ResidentBifTarget::SystemInfoSequentialTracer => (
                    ResidentBuildArgumentSelection::Explicit(Box::new([])),
                    holder
                        .system_info_sequential_tracer
                        .clone()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                ),
                ResidentBifTarget::NetKernelStartStopResult => (
                    ResidentBuildArgumentSelection::Explicit(Box::new([])),
                    holder
                        .net_kernel_result
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                ),
                ResidentBifTarget::CompatibilityBuild => {
                    let answer = holder
                        .compatibility_build
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    let plan = if let ResidentCompatibilityBuildAnswer::FetchLoaded(fetch) = answer
                    {
                        match fetch.prepare_plan() {
                            Ok(plan) => plan,
                            Err(selected_init_loaded::Failure::Retry) => {
                                return Err(ResidentStatelessBifFailure::HolderAllocation);
                            }
                            Err(selected_init_loaded::Failure::SystemLimit) => {
                                return Ok(ResidentStatelessBifInvocation::Synchronous {
                                    terminal: ResidentStatelessBifStagedTerminal::Exception {
                                        spec: ExceptionSpec::SystemLimit,
                                        value: None,
                                    },
                                    retained_pins: Vec::new(),
                                });
                            }
                            Err(selected_init_loaded::Failure::Invariant) => {
                                return Err(ResidentStatelessBifFailure::Dispatch);
                            }
                        }
                    } else {
                        answer
                            .prepare_plan()
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    };
                    (ResidentBuildArgumentSelection::Explicit(Box::new([])), plan)
                }
                ResidentBifTarget::RuntimeDebuggerNotify => {
                    let plan = holder
                        .runtime_debugger_notify
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    (ResidentBuildArgumentSelection::Prefix(3), plan)
                }
                ResidentBifTarget::MakeFun3 => {
                    let answer = holder
                        .make_fun3
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    let root_count = answer.environment_len;
                    let plan = answer
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    (ResidentBuildArgumentSelection::Prefix(root_count), plan)
                }
                ResidentBifTarget::DataConstruction => {
                    let answer = holder
                        .data_construction
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    let root_count = answer.root_count();
                    let plan = answer
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    (ResidentBuildArgumentSelection::Prefix(root_count), plan)
                }
                ResidentBifTarget::BinaryMatch => {
                    let answer = holder
                        .binary_match
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    match answer.prepare_plan(
                        &holder.arguments,
                        &holder.owner,
                        holder.resume_ip,
                        scope,
                    )? {
                        PreparedResidentBinaryMatchPlan::Matched {
                            plan,
                            cursor_update,
                        } => {
                            holder
                                .binary_match
                                .as_mut()
                                .expect("validated binary-match answer remains installed")
                                .cursor_update = cursor_update;
                            (
                                ResidentBuildArgumentSelection::Prefix(1),
                                plan.into_transaction_plan(),
                            )
                        }
                        PreparedResidentBinaryMatchPlan::Mismatch => {
                            return Ok(ResidentStatelessBifInvocation::Synchronous {
                                terminal: ResidentStatelessBifStagedTerminal::GuardFailed,
                                retained_pins: Vec::new(),
                            });
                        }
                    }
                }
                ResidentBifTarget::ReleaseInstallMismatch => {
                    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                        if !roots.is_empty() {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        let error = builder.atom(erly_symbols::Atom::known("error"))?;
                        let reason = builder.atom(
                            erly_symbols::Atom::from_utf8(b"no_erts_upgrade_path")
                                .expect("the release mismatch reason is a valid atom"),
                        )?;
                        let result = builder.tuple(&[error, reason])?;
                        builder.select_result(result)
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    (ResidentBuildArgumentSelection::Explicit(Box::new([])), plan)
                }
                ResidentBifTarget::ErlDebuggerBreakpointVerdict => (
                    ResidentBuildArgumentSelection::Explicit(Box::new([])),
                    holder
                        .erl_debugger_breakpoint
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .prepare_plan()
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
                ),
                ResidentBifTarget::ErlDebuggerRerouteArgs => {
                    let root_count = holder.arguments.len();
                    let plan = PreparedTermBuildPlan::build(root_count, |builder, roots| {
                        let mut list = builder.nil()?;
                        for ordinal in (0..roots.len()).rev() {
                            let value = builder.existing(
                                roots
                                    .get(ordinal)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            list = builder.cons(value, list)?;
                        }
                        builder.select_result(list)
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    (ResidentBuildArgumentSelection::Prefix(root_count), plan)
                }
                ResidentBifTarget::Stateless(_)
                | ResidentBifTarget::InitConfigFd { .. }
                | ResidentBifTarget::CodeAtomicLoad
                | ResidentBifTarget::ProcessDictionary { .. }
                | ResidentBifTarget::SystemLoggerSwap
                | ResidentBifTarget::InlineProcessBif(_)
                | ResidentBifTarget::RegexGlobalTrap => {
                    unreachable!("only resident compatibility targets enter this branch")
                }
            };
            return Ok(ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::ReturnBuild {
                    arguments,
                    pins: Box::new([]),
                    plan,
                },
                retained_pins: Vec::new(),
            });
        }

        let term_backend = ResidentStatelessBifTermBackend {
            arguments: &holder.arguments,
            scope: std::cell::RefCell::new(scope),
        };
        Self::invoke_resident_stateless_body(
            holder.target,
            holder.site,
            &mut holder.retirement_incident,
            &mut holder.trace_session_retirement,
            fcalls,
            &term_backend,
            table,
            prepared_fixed_atom,
            None,
            socket_registry_sender,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the shared body keeps disjoint original cohort fields and the exact term lender borrowed"
    )]
    #[inline(always)]
    pub(crate) fn invoke_resident_stateless_body(
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        retirement_incident: &mut Option<Box<dyn core::any::Any + Send>>,
        trace_session_retirement: &mut Vec<
            dreamvm_trace::registry::SelectedTraceSessionRetirementSource,
        >,
        fcalls: &mut i32,
        term_backend: &dyn TermScopeBackend,
        table: &dreamvm_bif_erlang::BifTable,
        prepared_fixed_atom: Option<erly_symbols::Atom>,
        prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
        socket_registry_sender: Option<&mut dyn dreamvm_bif_traits::NativeSocketRegistrySender>,
    ) -> Result<ResidentStatelessBifInvocation, ResidentStatelessBifFailure> {
        Self::invoke_resident_stateless_body_with_direct_atoms(
            target,
            site,
            retirement_incident,
            trace_session_retirement,
            fcalls,
            term_backend,
            table,
            prepared_fixed_atom,
            prepared_scope,
            socket_registry_sender,
            false,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the shared body keeps disjoint original cohort fields and the exact term lender borrowed"
    )]
    #[inline(always)]
    fn invoke_resident_stateless_body_with_direct_atoms(
        target: ResidentBifTarget,
        site: ResidentStatelessBifSite,
        retirement_incident: &mut Option<Box<dyn core::any::Any + Send>>,
        trace_session_retirement: &mut Vec<
            dreamvm_trace::registry::SelectedTraceSessionRetirementSource,
        >,
        fcalls: &mut i32,
        term_backend: &dyn TermScopeBackend,
        table: &dreamvm_bif_erlang::BifTable,
        prepared_fixed_atom: Option<erly_symbols::Atom>,
        mut prepared_scope: Option<&mut selected_native_entry::NativePreparedCountersAddScope<'_>>,
        socket_registry_sender: Option<&mut dyn dreamvm_bif_traits::NativeSocketRegistrySender>,
        allow_direct_atoms: bool,
        young_cursor_out: Option<&mut Option<Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>>>,
    ) -> Result<ResidentStatelessBifInvocation, ResidentStatelessBifFailure> {
        let brand = NativeCallBrand::new();
        let term_scope = TermScope::from_backend(&brand, term_backend);
        let args = BifArgs::from_scope(term_scope);
        let ResidentBifTarget::Stateless(bif) = target else {
            unreachable!("resident compatibility intercepts return before stateless BIF dispatch")
        };
        // Arithmetic Bif/GcBif instructions do not enter OTP's call dispatch
        // and carry no fixed function-call charge (emu/macros.tab and the
        // arithmetic instructions in emu/arith_instrs.tab). Keep dynamic models and
        // the body's separate proportional-work receipt unchanged.
        let opcode_arithmetic_baseline = matches!(
            site,
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif
        ) && table.entry_view(bif).is_some_and(|entry| {
            entry.module == "erlang"
                && entry.cost_model.constant().is_some()
                && matches!(
                    (entry.function, entry.arity),
                    ("+" | "-" | "bnot", 1)
                        | (
                            "+" | "-"
                                | "*"
                                | "/"
                                | "div"
                                | "rem"
                                | "band"
                                | "bor"
                                | "bxor"
                                | "bsl"
                                | "bsr",
                            2
                        )
                        | ("abs" | "ceil" | "floor" | "float" | "trunc" | "round", 1)
                )
        });
        let raw_cost = if opcode_arithmetic_baseline {
            0
        } else {
            table
                .reduction_cost(bif, args)
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
        };
        // OTP's call instruction owns the entry reduction of a light BIF, and
        // the in-place `bif` and `gc_bif` instructions bump none at all, so an
        // ordinary canonical BIF with the fixed one-reduction declaration pays
        // only its body at every one of these sites.
        let raw_cost = if matches!(
            site,
            ResidentStatelessBifSite::CallExt
                | ResidentStatelessBifSite::CallExtOnly
                | ResidentStatelessBifSite::TailApply
                | ResidentStatelessBifSite::Bif
                | ResidentStatelessBifSite::GcBif
        ) {
            table.external_call_body_cost(bif, raw_cost)
        } else {
            raw_cost
        };
        let scaled = raw_cost
            .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
            .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0)
            .min(i32::MAX as u32) as i32;
        *fcalls = fcalls.saturating_sub(scaled);

        let mut call_backend = ResidentStatelessBifCallBackend::with_prepared_fixed_atom(
            prepared_fixed_atom,
            retirement_incident,
            trace_session_retirement,
        );
        call_backend.direct_fixed_atoms =
            allow_direct_atoms && call_backend.prepared_fixed_atom.is_none();
        call_backend.allow_young_cursor =
            young_cursor_out.is_some() && call_backend.prepared_fixed_atom.is_none();
        call_backend.socket_registry_sender = socket_registry_sender;
        call_backend.reductions_remaining = (*fcalls).max(0) as u32;
        let mut call = NativeCall::from_backend(&brand, &mut call_backend);
        let prepared_dispatch = if site == ResidentStatelessBifSite::CallExt
            && let Some(scope) = prepared_scope.as_deref_mut()
            && Some(bif) == scope.expected_bif()
            && table.is_selected_counters_add(bif)
        {
            match scope.try_apply(&mut call, args) {
                dreamvm_bif_erlang::PreparedCountersAddAttempt::Applied(outcome)
                | dreamvm_bif_erlang::PreparedCountersAddAttempt::StagedFailure(outcome) => {
                    Some(Ok(outcome))
                }
                dreamvm_bif_erlang::PreparedCountersAddAttempt::Declined => None,
            }
        } else {
            if let Some(scope) = prepared_scope {
                scope.retire();
            }
            None
        };
        let dispatch = match prepared_dispatch {
            Some(outcome) => outcome,
            None => table.dispatch(bif, &mut call, args),
        };
        let extra = call.take_extra_reductions();
        let scaled_extra = extra
            .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
            .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0)
            .min(i32::MAX as u32) as i32;
        *fcalls = fcalls.saturating_sub(scaled_extra);
        let asynchronous = match dispatch {
            Ok(SelectedNativeOutcome::NotHandled)
                if site == ResidentStatelessBifSite::NifStartBifIntercept =>
            {
                Some(ResidentStatelessBifInvocation::NotHandled)
            }
            Ok(SelectedNativeOutcome::NotHandled) => {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            Ok(SelectedNativeOutcome::Return(_)) | Ok(SelectedNativeOutcome::Except(_)) => None,
            Ok(SelectedNativeOutcome::TrapFuture(future)) => {
                Some(ResidentStatelessBifInvocation::Trap(future))
            }
            Ok(SelectedNativeOutcome::YieldingBifStart(start)) => {
                Some(ResidentStatelessBifInvocation::Yielding(start))
            }
            Ok(SelectedNativeOutcome::MailboxAwaitStart(start)) => {
                Some(ResidentStatelessBifInvocation::MailboxAwait(start))
            }
            Ok(SelectedNativeOutcome::ExitBuild(_)) => {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            Err(_) => return Err(ResidentStatelessBifFailure::Dispatch),
        };
        // End the callback's exclusive backend borrow before terminal extraction.
        #[allow(clippy::drop_non_drop)]
        drop(call);
        let invocation = match asynchronous {
            Some(ResidentStatelessBifInvocation::NotHandled) => {
                // Only a refusal before terminal/effect admission can enter the
                // original loaded body. Published callback work is never replayed.
                if call_backend.terminal.is_some()
                    || call_backend.young_cursor_writer.is_some()
                    || !call_backend.retained_pins.is_empty()
                    || call_backend
                        .trace_session_retirement
                        .as_deref()
                        .is_some_and(|sources| !sources.is_empty())
                    || call_backend
                        .retirement_incident
                        .as_deref()
                        .is_some_and(Option::is_some)
                {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                ResidentStatelessBifInvocation::NotHandled
            }
            Some(invocation) => invocation,
            None => {
                if let Some(writer) = call_backend.young_cursor_writer.take()
                    && let Some(out) = young_cursor_out
                {
                    *out = Some(writer);
                    return Ok(ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnNil,
                        retained_pins: call_backend.retained_pins,
                    });
                }
                let terminal = call_backend
                    .terminal
                    .take()
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                ResidentStatelessBifInvocation::Synchronous {
                    terminal,
                    retained_pins: call_backend.retained_pins,
                }
            }
        };
        Ok(invocation)
    }

    #[cfg(test)]
    #[allow(
        clippy::type_complexity,
        reason = "an absent pre-invocation attempt differs from the exact target, callback outcome, and prepared fixed result"
    )]
    pub(crate) fn invoke_resident_stateless_bif_in_context(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
        context: &dreamvm_process::ProcessTermContext<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        atom_table: &dreamvm_atom_table::AtomTable,
    ) -> Result<
        Option<(
            PreparedResidentStatelessBifTarget,
            ResidentStatelessBifInvocation,
            Option<(erly_symbols::Atom, dreamvm_term::ExecutionWord)>,
        )>,
        ResidentStatelessBifFailure,
    > {
        self.invoke_resident_stateless_bif_in_context_with_cursor(
            request, context, table, atom_table, None,
        )
    }

    #[allow(
        clippy::type_complexity,
        reason = "an absent pre-invocation attempt differs from the exact target, callback outcome, and prepared fixed result"
    )]
    pub(crate) fn invoke_resident_stateless_bif_in_context_with_cursor(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
        context: &dreamvm_process::ProcessTermContext<'_>,
        table: &dreamvm_bif_erlang::BifTable,
        atom_table: &dreamvm_atom_table::AtomTable,
        mut young_cursor_out: Option<
            &mut Option<Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>>,
        >,
    ) -> Result<
        Option<(
            PreparedResidentStatelessBifTarget,
            ResidentStatelessBifInvocation,
            Option<(erly_symbols::Atom, dreamvm_term::ExecutionWord)>,
        )>,
        ResidentStatelessBifFailure,
    > {
        let ResidentBifTarget::Stateless(bif) = request.target else {
            return Ok(None);
        };
        if !matches!(
            request.site,
            ResidentStatelessBifSite::Bif
                | ResidentStatelessBifSite::GcBif
                | ResidentStatelessBifSite::CallExt
                | ResidentStatelessBifSite::CallExtOnly
                | ResidentStatelessBifSite::TailApply
                | ResidentStatelessBifSite::NifStartBifIntercept
        ) || table.entry_view(bif).is_none_or(|entry| {
            entry.module == "erlang"
                && matches!(
                    (entry.function, entry.arity),
                    ("map_size", 1) | ("raise", 3)
                )
        }) {
            return Ok(None);
        }
        let prepared_fixed_atom = match table.selected_nonreplayable_fixed_return_atom(bif) {
            Some(atom) => {
                let Ok(index) = atom_table.intern(atom.as_str()) else {
                    return Ok(None);
                };
                let Ok(word) = context.atom_word(&index) else {
                    return Ok(None);
                };
                Some((atom, word))
            }
            None if table.selected_once_only_resource_bif(bif) => return Ok(None),
            None => None,
        };
        let inline = request.inline_admission.is_some();
        let target = if inline {
            let admission = request
                .inline_admission
                .as_ref()
                .expect("inline admission was selected above");
            let arity = table
                .entry_view(bif)
                .and_then(|entry| usize::try_from(entry.arity).ok());
            if request.site != ResidentStatelessBifSite::CallExt
                || request.tail
                || request.resume_ip != self.ip
                || self.gates.resident_stateless_bif().is_some()
                || arity != Some(admission.arguments.len())
                || admission
                    .arguments
                    .iter()
                    .any(|word| *word != self.nil_word)
                || self.x_regs.len() < admission.arguments.len()
            {
                return Ok(None);
            }
            PreparedResidentStatelessBifTarget {
                generation: request.generation,
                _thread_bound: core::marker::PhantomData,
            }
        } else {
            self.prepare_resident_stateless_bif(request)?
        };
        let invocation = if inline {
            let outcome = {
                let admission = request
                    .inline_admission
                    .as_mut()
                    .expect("validated inline admission remains request-owned");
                let arguments = self
                    .x_regs
                    .get(..admission.arguments.len())
                    .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    context.with_term_read_loan(|loan| {
                        let term_backend = DirectProcessBifTermBackend {
                            arguments,
                            context: loan,
                        };
                        Self::invoke_resident_stateless_body_with_direct_atoms(
                            request.target,
                            request.site,
                            &mut admission.retirement_incident,
                            &mut admission.trace_session_retirement,
                            &mut self.fcalls,
                            &term_backend,
                            table,
                            prepared_fixed_atom.as_ref().map(|(atom, _)| atom.clone()),
                            None,
                            None,
                            prepared_fixed_atom.is_none(),
                            young_cursor_out.as_deref_mut(),
                        )
                    })
                }))
            };
            match outcome {
                Ok(Ok(invocation)) => invocation,
                Ok(Err(failure)) => {
                    // An invocation error can follow callback-side work. Keep
                    // the exact once-only outcome in its admitted owner before
                    // returning the failure to the scheduler.
                    self.publish_resident_stateless_bif_inline_admission(request)?;
                    return Err(failure);
                }
                Err(payload) => {
                    self.publish_resident_stateless_bif_inline_admission(request)?;
                    std::panic::resume_unwind(payload);
                }
            }
        } else {
            let holder = self
                .gates
                .resident_stateless_bif_mut()
                .as_mut()
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let holder: &mut ResidentStatelessBifCohort = holder;
            if !holder.literals_ready || holder.terminal.is_some() || holder.once_terminal.is_some()
            {
                return Ok(None);
            }
            context.with_term_read_loan(|loan| {
                let term_backend = DirectProcessBifTermBackend {
                    arguments: &holder.arguments,
                    context: loan,
                };
                Self::invoke_resident_stateless_body_with_direct_atoms(
                    holder.target,
                    holder.site,
                    &mut holder.retirement_incident,
                    &mut holder.trace_session_retirement,
                    &mut self.fcalls,
                    &term_backend,
                    table,
                    prepared_fixed_atom.as_ref().map(|(atom, _)| atom.clone()),
                    None,
                    None,
                    prepared_fixed_atom.is_none(),
                    young_cursor_out,
                )
            })?
        };
        Ok(Some((target, invocation, prepared_fixed_atom)))
    }

    pub(crate) fn settle_inline_young_cursor(
        &mut self,
        request: &mut ResidentStatelessBifRequest,
        target: PreparedResidentStatelessBifTarget,
        mut writer: Box<dyn dreamvm_bif_traits::NativeYoungCursorWriter>,
        context: &dreamvm_process::ProcessTermContext<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<InlineYoungCursorSettlement, ResidentStatelessBifFailure> {
        use dreamvm_bif_traits::{
            NativeYoungCursorContext, NativeYoungCursorFallback, NativeYoungCursorOutcome,
        };
        use dreamvm_term::{RegionSetTermBuildRejection, YoungAllocError};

        enum CursorExit {
            Capacity,
            Returned {
                extra_reductions: u32,
            },
            Exception {
                spec: ExceptionSpec,
                extra_reductions: u32,
            },
            Fallback,
        }

        let can_direct = request.inline_admission.as_ref().is_some_and(|admission| {
            request.site == ResidentStatelessBifSite::CallExt
                && !request.tail
                && request.resume_ip == self.ip
                && self.gates.resident_stateless_bif().is_none()
                && self.stateless_vacant.is_none()
                && admission.is_rootless_and_unmodified(self.nil_word)
                && admission.arguments.len() <= self.x_regs.len()
        });

        let mut exit = CursorExit::Capacity;
        let built = {
            let args: &[dreamvm_term::ExecutionWord] =
                if let Some(admission) = request.inline_admission.as_ref() {
                    self.x_regs
                        .get(..admission.arguments.len())
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?
                } else {
                    let holder = self
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .filter(|holder| {
                            holder.generation == target.generation && holder.terminal.is_none()
                        })
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                    &holder.arguments
                };
            context.with_current_scope(|scope| {
                let nil = scope.nil();
                let empty_tuple = scope.empty_tuple();
                let prepared = prepare_young_cursor(writer.as_mut(), args, scope);
                if !prepared {
                    exit = CursorExit::Fallback;
                    return Ok(None);
                }
                let (min_words, cold_slots) = writer.capacity_hint();
                scope.note_young_cursor_demand(min_words);
                let res = scope.with_young_built_term(min_words, cold_slots, |cursor| {
                    let mut intern = |name: &str| {
                        atoms
                            .intern(name)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)
                    };
                    let mut ctx = NativeYoungCursorContext {
                        cursor,
                        args,
                        nil,
                        empty_tuple,
                        intern_atom: &mut intern,
                    };
                    match writer.write(&mut ctx)? {
                        NativeYoungCursorOutcome::Return {
                            word,
                            extra_reductions,
                        } => {
                            exit = CursorExit::Returned { extra_reductions };
                            Ok(word)
                        }
                        NativeYoungCursorOutcome::Exception {
                            spec,
                            extra_reductions,
                        } => {
                            exit = CursorExit::Exception {
                                spec,
                                extra_reductions,
                            };
                            Err(YoungAllocError::OutOfSpace { needed_words: 0 })
                        }
                        NativeYoungCursorOutcome::Fallback => {
                            exit = CursorExit::Fallback;
                            Err(YoungAllocError::OutOfSpace { needed_words: 0 })
                        }
                    }
                });
                if matches!(res, Ok(Some(_))) {
                    let (_, occupied) = scope.young_allocation_pressure_base();
                    dreamvm_term::refresh_young_alloc_occupancy(occupied);
                }
                res
            })
        };

        match (built, exit) {
            (Ok(Some(built)), CursorExit::Returned { extra_reductions }) => {
                if extra_reductions > 0 {
                    self.charge_raw_reductions(extra_reductions);
                }
                if can_direct {
                    let mut result_word = self.nil_word;
                    built.publish_into(&mut result_word);
                    if self
                        .write_process_word(request.destination, result_word)
                        .is_ok()
                    {
                        let admission = request
                            .inline_admission
                            .take()
                            .expect("validated rootless admission remains request-owned");
                        self.stateless_vacant = Some(admission.into_vacant_storage());
                        return Ok(InlineYoungCursorSettlement::Direct);
                    }
                    self.publish_resident_stateless_bif_inline_admission(request)?;
                    let holder = self
                        .gates
                        .resident_stateless_bif_mut()
                        .as_mut()
                        .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                    if holder.generation != target.generation || holder.terminal.is_some() {
                        return Err(ResidentStatelessBifFailure::StaleRequest);
                    }
                    holder.result = result_word;
                    holder.terminal = Some(ResidentStatelessBifTerminal::Return);
                    return Ok(InlineYoungCursorSettlement::Replay);
                }
                self.publish_resident_stateless_bif_inline_admission(request)?;
                self.finish_resident_stateless_bif_return_build(target, built)?;
                Ok(InlineYoungCursorSettlement::Replay)
            }
            (
                _,
                CursorExit::Exception {
                    spec,
                    extra_reductions,
                },
            ) => {
                if extra_reductions > 0 {
                    self.charge_raw_reductions(extra_reductions);
                }
                self.publish_resident_stateless_bif_inline_admission(request)?;
                Ok(InlineYoungCursorSettlement::Pending(
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                ))
            }
            (Ok(None), CursorExit::Capacity) => {
                self.publish_resident_stateless_bif_inline_admission(request)?;
                Ok(InlineYoungCursorSettlement::Pending(
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnYoungCursor(writer),
                        retained_pins: Vec::new(),
                    },
                ))
            }
            (Err(RegionSetTermBuildRejection::Capacity), _) => {
                self.publish_resident_stateless_bif_inline_admission(request)?;
                Ok(InlineYoungCursorSettlement::Pending(
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::Exception {
                            spec: ExceptionSpec::SystemLimit,
                            value: None,
                        },
                        retained_pins: Vec::new(),
                    },
                ))
            }
            _ => {
                self.publish_resident_stateless_bif_inline_admission(request)?;
                match writer.into_fallback() {
                    NativeYoungCursorFallback::Yielding(start) => {
                        self.finish_resident_stateless_bif_yielding(target, start)?;
                        Ok(InlineYoungCursorSettlement::Replay)
                    }
                    NativeYoungCursorFallback::Exception(spec) => {
                        Ok(InlineYoungCursorSettlement::Pending(
                            ResidentStatelessBifInvocation::Synchronous {
                                terminal: ResidentStatelessBifStagedTerminal::Exception {
                                    spec,
                                    value: None,
                                },
                                retained_pins: Vec::new(),
                            },
                        ))
                    }
                    NativeYoungCursorFallback::Build(plan) => {
                        let invocation = ResidentStatelessBifInvocation::Synchronous {
                            terminal: ResidentStatelessBifStagedTerminal::ReturnBuild {
                                arguments: ResidentBuildArgumentSelection::Explicit(Box::new([])),
                                pins: Box::new([]),
                                plan,
                            },
                            retained_pins: Vec::new(),
                        };
                        match self.settle_inline_stateless_build(
                            target, invocation, context, lease, atoms,
                        )? {
                            None => Ok(InlineYoungCursorSettlement::Replay),
                            Some(invocation) => {
                                Ok(InlineYoungCursorSettlement::Pending(invocation))
                            }
                        }
                    }
                }
            }
        }
    }

    /// Attempt the codec-only result after its argument read closes. General
    /// native returns keep their original settlement path.
    pub(crate) fn settle_inline_etf_decode(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        invocation: ResidentStatelessBifInvocation,
        context: &dreamvm_process::ProcessTermContext<'_>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<Option<ResidentStatelessBifInvocation>, ResidentStatelessBifFailure> {
        let ResidentStatelessBifInvocation::Synchronous {
            terminal:
                ResidentStatelessBifStagedTerminal::ReturnEtfDecode {
                    input,
                    options,
                    has_options,
                },
            retained_pins,
        } = invocation
        else {
            return Err(ResidentStatelessBifFailure::Dispatch);
        };
        use dreamvm_bif_erlang::SelectedEtfCursorBuild as Build;
        let domain = context
            .with_term_read_loan(|loan| loan.etf_encode_identity_domain())
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let attempt = context
            .with_current_scope(|scope| {
                dreamvm_bif_erlang::try_build_etf_in_young_cursor(
                    scope,
                    atoms,
                    &domain,
                    &input,
                    options,
                    self.fcalls,
                    || Ok(()),
                )
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        match attempt {
            Build::Returned {
                built,
                work_charged,
                ..
            } => {
                // Match the yielding owner's base, completion and raw units.
                self.charge_reductions(
                    2u32.saturating_add(u32::try_from(work_charged / 128).unwrap_or(u32::MAX)),
                );
                self.finish_resident_stateless_bif_return_build(target, built)?;
                Ok(None)
            }
            Build::Unsupported => Ok(Some(ResidentStatelessBifInvocation::Yielding(
                dreamvm_bif_erlang::start_selected_binary_to_term(has_options),
            ))),
            Build::Retry(premeasure) => Ok(Some(ResidentStatelessBifInvocation::Yielding(
                dreamvm_bif_erlang::start_selected_binary_to_term_premeasured(
                    has_options,
                    premeasure,
                ),
            ))),
            Build::Badarg | Build::SystemLimit => {
                let spec = if matches!(attempt, Build::Badarg) {
                    ExceptionSpec::Badarg
                } else {
                    ExceptionSpec::SystemLimit
                };
                self.charge_reductions(2);
                Ok(Some(ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::Exception { spec, value: None },
                    retained_pins,
                }))
            }
        }
    }

    /// Try the canonical result writer under the original dispatcher lender.
    /// A miss keeps the exact prepared receipt in the original invocation.
    pub(crate) fn settle_inline_stateless_build(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        invocation: ResidentStatelessBifInvocation,
        context: &dreamvm_process::ProcessTermContext<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<Option<ResidentStatelessBifInvocation>, ResidentStatelessBifFailure> {
        let ResidentStatelessBifInvocation::Synchronous {
            terminal:
                ResidentStatelessBifStagedTerminal::ReturnBuild {
                    arguments,
                    pins,
                    plan,
                },
            mut retained_pins,
        } = invocation
        else {
            return Ok(Some(invocation));
        };
        let mut selected = Vec::new();
        selected
            .try_reserve_exact(arguments.len().saturating_add(pins.len()))
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        for index in arguments.iter() {
            let holder = self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .filter(|holder| {
                    holder.generation == target.generation && holder.terminal.is_none()
                })
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let word = self
                .resident_bif_argument_word(holder, index)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let mut pin = None;
            context
                .with_term_ref(word, &mut |value| {
                    pin = Some(dreamvm_gc::ProcessTermScope::pin_term_ref(&value));
                })
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
            selected.push(
                pin.ok_or(ResidentStatelessBifFailure::TerminalInstall)?
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
            );
        }
        for ordinal in pins {
            selected.push(
                retained_pins
                    .get_mut(ordinal)
                    .and_then(Option::take)
                    .ok_or(ResidentStatelessBifFailure::TerminalInstall)?,
            );
        }
        let attempt = context
            .try_stateless_term_tail_build(lease, plan, selected, atoms)
            .map_err(|failure| {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(failure)))
                {
                    contain_inline_owned_drop(incident);
                    tracing::error!(
                        target: "dreamvm_sched::resident_build",
                        consumer = "term tail refusal",
                        "selected resident build contained an owner retirement panic"
                    );
                }
                ResidentStatelessBifFailure::TerminalInstall
            })?;
        match attempt {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => {
                self.finish_resident_stateless_bif_return_build(target, built)?;
                Ok(None)
            }
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => {
                Ok(Some(ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending),
                    retained_pins,
                }))
            }
        }
    }

    /// Pin one exact argument for post-call terminal construction.
    #[doc(hidden)]
    pub fn pin_resident_stateless_bif_argument(
        &self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        index: usize,
    ) -> Result<dreamvm_term::RegionSetPinnedTerm, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let word = self
            .resident_bif_argument_word(holder, index)
            .filter(|_| holder.generation == target.generation && holder.terminal.is_none())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        scope
            .with_term_ref(word, |value| {
                dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Publish a synchronous argument return without exposing its word.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_return_argument(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        index: usize,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let value = self
            .resident_bif_argument_word(holder, index)
            .filter(|_| holder.generation == target.generation && holder.terminal.is_none())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        holder.result = value;
        holder.terminal = Some(ResidentStatelessBifTerminal::Return);
        Ok(())
    }

    /// Publish one owner-scoped immediate or fixed preprepared atom terminal.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_return_immediate(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        value: dreamvm_term::ExecutionWord,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.result = value;
        holder.terminal = Some(ResidentStatelessBifTerminal::Return);
        Ok(())
    }

    /// Publish one atomically built synchronous return.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_return_build(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        mut result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(&mut holder.result);
        holder.terminal = Some(ResidentStatelessBifTerminal::Return);
        drop(literal_area_admissions);
        Ok(())
    }

    /// Publish ordered binary-match results into the exact unpublished suffix.
    #[doc(hidden)]
    pub fn finish_resident_binary_match_build(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        result: dreamvm_gc::ProcessBuiltTerm,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let current_ip = self.ip;
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let holder = &mut **holder;
        let answer = holder
            .binary_match
            .as_ref()
            .filter(|_| {
                holder.generation == target.generation
                    && holder.resume_ip == current_ip
                    && holder.target == ResidentBifTarget::BinaryMatch
                    && holder.terminal.is_none()
            })
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let outputs = holder
            .arguments
            .get_mut(answer.input_count..)
            .filter(|outputs| outputs.len() == answer.destinations.len())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if result.cohort_len() != Some(outputs.len()) {
            return Err(ResidentStatelessBifFailure::TerminalInstall);
        }
        let result = result
            .into_cohort()
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let mut results = result.into_values();
        for output in outputs.iter_mut() {
            let mut result = results
                .next()
                .expect("the validated result cohort matches its outputs");
            let _literal_area_admissions = result.take_literal_area_admission_custody();
            result.publish_into(output);
        }
        assert!(results.next().is_none());
        if let Some(position) = answer.cursor_update {
            publish_vm_match_cursor(
                &dreamvm_process::ProcessTermContext::new(heap),
                outputs[0],
                position,
            )?;
        }
        holder.terminal = Some(ResidentStatelessBifTerminal::Return);
        Ok(())
    }

    /// Publish a guard failure without allocating an exception.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_guard_failure(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.terminal = Some(ResidentStatelessBifTerminal::GuardFailed);
        Ok(())
    }

    /// Publish one complete resident exception terminal.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_exception(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        exception: ResidentException,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.fail != Label::NO_FAIL
            || holder.terminal.is_some()
            || holder.exception.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.exception = Some(exception);
        holder.terminal = Some(ResidentStatelessBifTerminal::Exception);
        Ok(())
    }

    /// Install a value-only user raise from its original rooted argument.
    ///
    /// The stateless holder retains that argument through the same running
    /// inventory that will visit the installed exception. No tuple, pin, or
    /// second term owner is needed for this single semantic role.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_user_raise_value(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        reason_argument: usize,
        metadata: ResidentExceptionInstallMetadata,
        owner_nil: dreamvm_term::ExecutionWord,
    ) -> Result<(), ResidentStatelessBifFailure> {
        if metadata.term_count() != 1
            || !matches!(metadata.roles().next(), Some(OwnedExceptionTermRole::Value))
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.fail != Label::NO_FAIL
            || holder.terminal.is_some()
            || holder.exception.is_some()
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let reason = holder
            .arguments
            .get(reason_argument)
            .copied()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let exception = metadata.finish_owner_minted_value(reason, owner_nil);
        self.finish_resident_stateless_bif_exception(target, exception)
    }

    /// Publish a once-only exception and consume its saved scalar decision.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_once_exception(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        spec: ExceptionSpec,
        exception: ResidentException,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let saved_matches = match holder.once_terminal.as_ref() {
            Some(ResidentStatelessBifOnceTerminal::Exception(saved)) => *saved == spec,
            Some(ResidentStatelessBifOnceTerminal::MapSizeBadmap) => spec == ExceptionSpec::Badmap,
            Some(ResidentStatelessBifOnceTerminal::RootlessBuild(_)) | None => false,
        };
        if holder.generation != target.generation
            || holder.terminal.is_some()
            || holder.exception.is_some()
            || !saved_matches
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.exception = Some(exception);
        holder.terminal = Some(ResidentStatelessBifTerminal::Exception);
        holder.once_terminal = None;
        Ok(())
    }

    /// Publish one selected asynchronous trap start.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_trap(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        future: dreamvm_error::TrapFuture,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.terminal = Some(ResidentStatelessBifTerminal::Trap(future));
        Ok(())
    }

    /// Publish one selected yielding admission start.
    #[doc(hidden)]
    pub fn finish_resident_stateless_bif_yielding(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        start: dreamvm_error::YieldingBifStart,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || holder.terminal.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.terminal = Some(ResidentStatelessBifTerminal::Yielding(start));
        Ok(())
    }

    /// Validate the exact external stateless call retained by a mailbox start.
    #[doc(hidden)]
    pub fn validate_resident_stateless_bif_mailbox_await(
        &self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_resident_stateless_mailbox_destination(target, false)
    }

    fn validate_resident_stateless_mailbox_destination(
        &self,
        target: PreparedResidentStatelessBifTarget,
        awaiting_return: bool,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let site_matches = match holder.site {
            ResidentStatelessBifSite::CallExt => !holder.tail,
            ResidentStatelessBifSite::CallExtOnly
            | ResidentStatelessBifSite::TailApply
            | ResidentStatelessBifSite::NifStartBifIntercept => holder.tail,
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => false,
        };
        if holder.generation != target.generation
            || holder.resume_ip != self.ip
            || !matches!(holder.target, ResidentBifTarget::Stateless(_))
            || !site_matches
            || holder.destination != Register::X(0)
            || holder.fail != Label::NO_FAIL
            || !holder.literals_ready
            || if awaiting_return {
                !matches!(
                    holder.terminal,
                    Some(ResidentStatelessBifTerminal::MailboxAwait)
                )
            } else {
                holder.terminal.is_some()
            }
            || holder.exception.is_some()
            || holder.once_terminal.is_some()
            || self.x_regs.is_empty()
            || self.cold.parked_direct_process_bif_trap.is_some()
            || self.direct_tail_return_pending
            || self.direct_tail_return_after_yielding
            || self.terminate_on_resume
            || self.resume_via_sentinel_return
            || (!holder.tail && self.ip.checked_add(1).is_none())
            || !self.dispatch_module.as_ref().is_some_and(|owner| {
                holder.owner.same_owner(owner)
                    && holder
                        .owner
                        .same_activated_generation(&owner.dispatch_borrow())
            })
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(())
    }

    /// Mark the validated stateless holder at mailbox send prepublication.
    ///
    /// Its roots and exact return authority remain in the complete inventory
    /// until the selected mailbox destination publishes a result.
    #[doc(hidden)]
    pub fn arm_resident_stateless_bif_mailbox_await(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_mailbox_await(target)?;
        self.gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("a validated mailbox start retains its stateless holder")
            .terminal = Some(ResidentStatelessBifTerminal::MailboxAwait);
        Ok(())
    }

    /// Validate the retained stateless destination before mailbox return.
    #[doc(hidden)]
    pub fn validate_resident_stateless_mailbox_return_prepublication(
        &self,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let Some(holder) = self.gates.resident_stateless_bif().as_ref() else {
            return Ok(false);
        };
        self.validate_resident_stateless_mailbox_destination(
            PreparedResidentStatelessBifTarget {
                generation: holder.generation,
                _thread_bound: core::marker::PhantomData,
            },
            true,
        )?;
        Ok(true)
    }

    /// Publish a previously validated mailbox result and its native continuation.
    #[doc(hidden)]
    pub fn publish_resident_stateless_mailbox_return(
        &mut self,
        mut result: dreamvm_gc::ProcessBuiltTerm,
    ) {
        let literal_area_admissions = result.take_literal_area_admission_custody();
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .take()
            .expect("a validated mailbox return retains its stateless holder");
        result.publish_into(
            self.x_regs
                .first_mut()
                .expect("a validated stateless mailbox destination retains X0"),
        );
        if !holder.tail {
            self.ip += 1;
        } else {
            match self.pop_return_frame() {
                Some(frame)
                    if frame.return_ip == APPLY_FUN_RETURN_SENTINEL
                        || frame.return_attachment.is_some() =>
                {
                    self.push_return_frame(frame);
                    self.resume_via_sentinel_return = true;
                }
                Some(frame) => {
                    self.y_top = frame.caller_y_top;
                    self.restore_stack_words(frame.caller_stack_words);
                    self.ip = frame.return_ip;
                    if let Some(module) = frame.return_module {
                        self.dispatch_module = Some(module);
                    }
                }
                None => self.terminate_on_resume = true,
            }
        }
        drop(literal_area_admissions);
    }

    /// Decline only an original local replacement before terminal or effect.
    /// Keep its activated BEAM body and caller frame, skipping the entry marker.
    #[doc(hidden)]
    pub fn finish_resident_stateless_local_fallback(
        &mut self,
        request: &ResidentStatelessBifRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(request)?;
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if request.site != ResidentStatelessBifSite::NifStartBifIntercept
            || !matches!(request.target, ResidentBifTarget::Stateless(_))
            || !request.tail
            || self.ip != request.resume_ip
            || self
                .dispatch_module
                .as_ref()
                .is_none_or(|owner| !owner.dispatch_borrow().same_dispatch_owner(&request.owner))
            || holder.once_terminal.is_some()
            || !holder.trace_session_retirement.is_empty()
            || holder.retirement_incident.is_some()
            || !matches!(
                request.owner.module().instructions.get(self.ip),
                Some(Instruction::Label { .. } | Instruction::NifStartBifIntercept { .. })
            )
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let successor = self
            .ip
            .checked_add(1)
            .filter(|ip| *ip < request.owner.module().instructions.len())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        self.clear_resident_stateless_bif();
        self.ip = successor;
        Ok(())
    }

    /// Retire an exact unpublished stateless-BIF request after failure.
    #[doc(hidden)]
    pub fn abort_resident_stateless_bif(
        &mut self,
        request: ResidentStatelessBifRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_resident_stateless_bif_request(&request)?;
        self.clear_resident_stateless_bif();
        Ok(())
    }
}

impl ProcessImpl {
    /// Build a direct process result after its lexical argument read closes.
    /// Every failed transaction retains the writer for ordinary settlement.
    /// This scope cannot collect: lifecycle and mailbox roots belong to the
    /// scheduler's complete resident inventory, outside ProcessImpl.
    pub(crate) fn try_build_direct_process_bif_young_cursor(
        &self,
        call: &ResidentProcessBifCall,
        writer: &mut dyn dreamvm_bif_traits::NativeYoungCursorWriter,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, u32), Option<(ExceptionSpec, u32)>> {
        let args = if let Some(target) = call.materialized_target {
            let holder = self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .filter(|holder| holder.generation == target.generation)
                .ok_or(None)?;
            holder.arguments.as_ref()
        } else {
            self.x_regs.get(..call.argument_count).ok_or(None)?
        };
        Self::try_build_young_cursor(args, writer, scope, atoms)
    }

    /// Retry an intact writer after complete-root capacity service.
    #[doc(hidden)]
    pub fn try_build_resident_stateless_young_cursor(
        &self,
        target: PreparedResidentStatelessBifTarget,
        writer: &mut dyn dreamvm_bif_traits::NativeYoungCursorWriter,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, u32), Option<(ExceptionSpec, u32)>> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .filter(|holder| holder.generation == target.generation)
            .ok_or(None)?;
        Self::try_build_young_cursor(&holder.arguments, writer, scope, atoms)
    }

    fn try_build_young_cursor(
        args: &[ProcessWord],
        writer: &mut dyn dreamvm_bif_traits::NativeYoungCursorWriter,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        atoms: &dreamvm_atom_table::AtomTable,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, u32), Option<(ExceptionSpec, u32)>> {
        use dreamvm_bif_traits::{NativeYoungCursorContext, NativeYoungCursorOutcome};
        let nil = scope.nil();
        let empty_tuple = scope.empty_tuple();
        if !prepare_young_cursor(writer, args, scope) {
            return Err(None);
        }
        let (words, cold) = writer.capacity_hint();
        scope.note_young_cursor_demand(words);
        let mut extra = 0;
        let mut exception = None;
        let built = scope.with_young_built_term(words, cold, |cursor| {
            let mut intern = |name: &str| {
                atoms
                    .intern(name)
                    .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
            };
            let mut context = NativeYoungCursorContext {
                cursor,
                args,
                nil,
                empty_tuple,
                intern_atom: &mut intern,
            };
            match writer.write(&mut context)? {
                NativeYoungCursorOutcome::Return {
                    word,
                    extra_reductions,
                } => {
                    extra = extra_reductions;
                    Ok(word)
                }
                NativeYoungCursorOutcome::Exception {
                    spec,
                    extra_reductions,
                } => {
                    exception = Some((spec, extra_reductions));
                    Err(dreamvm_term::YoungAllocError::OutOfSpace { needed_words: 0 })
                }
                NativeYoungCursorOutcome::Fallback => {
                    Err(dreamvm_term::YoungAllocError::OutOfSpace { needed_words: 0 })
                }
            }
        });
        match built {
            Ok(Some(built)) => {
                let (_, occupied) = scope.young_allocation_pressure_base();
                dreamvm_term::refresh_young_alloc_occupancy(occupied);
                Ok((built, extra))
            }
            _ => Err(exception),
        }
    }
}

#[cfg(test)]
mod current_pid_tests {
    use super::*;

    #[test]
    fn borrowed_current_pid_recipe_requires_original_process_binding() {
        let vm = dreamvm_term::VmIdentityDomain::new();
        let pid = vm.mint_pid(17, 23).unwrap();
        let other = vm.mint_pid(19, 23).unwrap();
        let foreign_vm = dreamvm_term::VmIdentityDomain::new();
        let foreign = foreign_vm.mint_pid(17, 23).unwrap();
        let external = Pid::external(pid.to_erly());
        assert_eq!(
            foreign, pid,
            "the original wire equality is deliberately broader"
        );
        assert_eq!(external, pid);
        let mut backend = ResidentStatelessBifCallBackend::new(true);
        assert!(!backend.install_return_current_pid(&pid));
        backend.current_pid = Some(&pid);
        for rejected in [&other, &foreign, &external] {
            assert!(!backend.install_return_current_pid(rejected));
            assert!(backend.terminal.is_none());
        }
        let same_identity = pid.clone();
        assert!(backend.install_return_current_pid(&same_identity));
        assert!(matches!(
            backend.terminal,
            Some(ResidentStatelessBifStagedTerminal::ReturnCurrentPid)
        ));
        assert!(backend.retained_pins.is_empty());
        assert!(!backend.install_return_current_pid(&pid));
    }
}

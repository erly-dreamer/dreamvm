//! One interpreter-owned `erlang:match_spec_test/3` request.
//!
//! The original specification and against term leave the process heap in one
//! bounded cohort detach. The selected ETS compiler/evaluator owns the only
//! syntax and semantic program. This holder is separate from call tracing:
//! tracing the BIF call may be active at the same instruction pointer.

use super::*;
use dreamvm_ets::{
    SelectedMatchSpecDiagnosticNodeCursor, SelectedMatchSpecDiagnosticNodeProgress,
    SelectedMatchSpecLintDialect, SelectedMatchSpecLintSeverity, SelectedMatchSpecTestWorkspace,
};
use dreamvm_ets::{
    SelectedMatchSpecLintReport, SelectedMatchSpecTestProgress, SelectedTraceBodyOutcome,
};

/// The exact same-instruction source request. It carries no term word.
#[doc(hidden)]
pub struct SelectedMatchSpecSourceRequest {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    primitive_result: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One once-owned expression build withdrawn for scheduler-side admission.
#[doc(hidden)]
pub struct SelectedMatchSpecExpressionBuild {
    pub sources: Vec<OwnedTerm>,
    pub plan: PreparedTermBuildPlan,
}

/// The exact once-owned terminal plan withdrawn for scheduler settlement.
#[doc(hidden)]
pub struct SelectedMatchSpecTerminalBuild {
    /// Diagnostic, list cell, or final process result.
    pub kind: SelectedMatchSpecTerminalBuildKind,
    /// The exact immutable source roles retained across refusal.
    pub owned: Vec<OwnedTerm>,
    /// The sealed one-step destination recipe.
    pub plan: PreparedTermBuildPlan,
}

/// Destination of one retained bounded terminal step.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedMatchSpecTerminalBuildKind {
    /// One `{Severity, Bytes}` diagnostic source.
    Diagnostic,
    /// One cons cell for the ordered diagnostics list.
    ListCell,
    /// The final `{ok,...}` or `{error,...}` process result.
    Final,
}

/// Source admission or semantic-service refusal.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum SelectedMatchSpecSourceFailure {
    #[error("stale match-spec test source request")]
    StaleRequest,
    #[error("match-spec test source is unavailable")]
    SourceUnavailable,
    #[error("match-spec test source projection failed")]
    SourceProjection,
    #[error("match-spec test host storage refused")]
    Storage,
}

/// One bounded diagnostic and final-list construction, with every byte
/// derived from the original retained lint report.
#[allow(clippy::large_enum_variant)]
pub(super) enum MatchSpecDiagnosticPhase {
    Next,
    Scanning(SelectedMatchSpecDiagnosticNodeCursor),
    Source(dreamvm_term::OwnedTermNodeSource),
    SourceWord(ProcessWord),
    Printing,
    PrintedTerm(dreamvm_bif_erlang::MatchSpecDiagnosticBytes),
    MessageBytes(dreamvm_bif_erlang::MatchSpecDiagnosticBytes),
    Building {
        owned: Option<Vec<OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
    },
    List {
        owned: Option<Vec<OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
    },
    Final {
        owned: Option<Vec<OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
    },
    Installed,
}

pub(super) struct MatchSpecDiagnosticRender {
    pub(super) index: usize,
    pub(super) list_next: usize,
    pub(super) built: Vec<OwnedTerm>,
    pub(super) list_tail: OwnedTerm,
    pub(super) phase: MatchSpecDiagnosticPhase,
}

impl MatchSpecDiagnosticRender {
    fn new() -> Self {
        Self {
            index: 0,
            list_next: 0,
            built: Vec::new(),
            list_tail: OwnedTerm::portable_nil(),
            phase: MatchSpecDiagnosticPhase::Next,
        }
    }
}

crate::resident_owner_transfer::cold_plain_box!(
    pub(super) struct SelectedMatchSpecWorkspaceBox(pub(super) SelectedMatchSpecTestWorkspace);
);
crate::resident_owner_transfer::cold_custody_box!(
    pub(super) struct SelectedMatchSpecSemanticBox(pub(super) selected_call_trace::SourceRequest);
);
crate::resident_owner_transfer::cold_custody_box!(
    pub(super) struct SelectedCallTracePrimitiveBox(pub(super) SelectedCallTracePrimitive);
);
crate::resident_owner_transfer::cold_custody_box!(
    pub(super) struct MatchSpecDiagnosticRenderBox(pub(super) MatchSpecDiagnosticRender);
);

pub(super) enum SelectedMatchSpecStage {
    AwaitingDetach,
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
    Evaluating {
        against: OwnedTerm,
        workspace: SelectedMatchSpecWorkspaceBox,
        semantic: Option<SelectedMatchSpecSemanticBox>,
        primitive: Option<SelectedCallTracePrimitiveBox>,
        source_cache: selected_call_trace::SourceCache,
        result: Option<OwnedTerm>,
    },
    Terminal {
        outcome: Option<SelectedTraceBodyOutcome>,
        report: SelectedMatchSpecLintReport,
        result: Option<OwnedTerm>,
        render: MatchSpecDiagnosticRenderBox,
    },
}

pub(super) struct SelectedMatchSpecHolder {
    pub(super) generation: core::num::NonZeroU64,
    pub(super) resume_ip: usize,
    pub(super) dispatch: ModuleInfoDispatchSite,
    pub(super) owner: ExecutionModuleDispatchBorrow,
    pub(super) dialect: SelectedMatchSpecLintDialect,
    pub(super) semantic_spare:
        Option<crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>>,
    pub(super) render_spare:
        Option<crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>>,
    pub(super) stage: SelectedMatchSpecStage,
}

const _: () = assert!(core::mem::size_of::<SelectedMatchSpecHolder>() <= 512);

// The complete cold transaction stays behind one fallibly admitted owner.
// An absent operation retains no space for the largest compiler/evaluator stage.
pub(super) struct SelectedMatchSpecOwner(Box<[SelectedMatchSpecHolder; 1]>);

impl SelectedMatchSpecOwner {
    pub(super) fn holder(&self) -> &SelectedMatchSpecHolder {
        &self.0[0]
    }

    pub(super) fn holder_mut(&mut self) -> &mut SelectedMatchSpecHolder {
        &mut self.0[0]
    }

    fn try_admit(holder: SelectedMatchSpecHolder) -> Result<Self, SelectedMatchSpecSourceFailure> {
        let mut exact = Vec::new();
        exact
            .try_reserve_exact(1)
            .map_err(|_| SelectedMatchSpecSourceFailure::Storage)?;
        if exact.capacity() != 1 {
            return Err(SelectedMatchSpecSourceFailure::Storage);
        }
        exact.push(holder);
        // Exact capacity and length make boxing a transfer without shrinking.
        let boxed: Box<[SelectedMatchSpecHolder; 1]> = exact
            .into_boxed_slice()
            .try_into()
            .map_err(|_| SelectedMatchSpecSourceFailure::Storage)?;
        Ok(Self(boxed))
    }
}

impl ProcessImpl {
    fn validate_match_spec_source_request(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        let holder = self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
        {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        Ok(())
    }

    fn with_selected_match_spec_semantic<R>(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        use_semantic: impl FnOnce(&mut selected_call_trace::SourceRequest) -> R,
    ) -> Result<R, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            semantic: Some(semantic),
            ..
        } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Ok(use_semantic(semantic))
    }

    /// Whether this request names an evaluator semantic service rather than
    /// the original two-argument detach.
    #[doc(hidden)]
    pub fn selected_match_spec_semantic_pending(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<bool, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        Ok(matches!(
            self.selected_match_spec_test
                .as_ref()
                .map(SelectedMatchSpecOwner::holder)
                .expect("validated holder")
                .stage,
            SelectedMatchSpecStage::Evaluating {
                semantic: Some(_),
                ..
            }
        ))
    }

    /// Settle a source-free expression projection under the original lease.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_expression_projection(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        lease: &SchedulerTermLease,
    ) -> Result<Option<bool>, SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| {
            semantic.finish_expression_projection(lease)
        })?
        .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Withdraw one prepared owned expression build without losing its source.
    #[doc(hidden)]
    pub fn take_selected_match_spec_expression_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<SelectedMatchSpecExpressionBuild>, SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| semantic.take_expression_build())
            .map(|build| {
                build.map(|build| SelectedMatchSpecExpressionBuild {
                    sources: build.sources,
                    plan: build.plan,
                })
            })
    }

    /// Restore one refused owned expression build for exact retry.
    #[doc(hidden)]
    pub fn restore_selected_match_spec_expression_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        build: SelectedMatchSpecExpressionBuild,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| {
            semantic.restore_expression_build(selected_call_trace::ExpressionBuild {
                sources: build.sources,
                plan: build.plan,
            })
        })?
        .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Deliver the owned value built from the original expression sources.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_expression_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        source: OwnedTerm,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| {
            semantic.finish_expression_build(source)
        })?
        .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Settle one map lookup from the retained original input.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_map_lookup(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        lease: &SchedulerTermLease,
    ) -> Result<Option<bool>, SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| {
            if !semantic.map_finish_pending() {
                return Ok(None);
            }
            semantic.finish_map_lookup(lease).map(Some)
        })?
        .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Withdraw the normalized source plan from the current lint/compiler.
    #[doc(hidden)]
    pub fn take_match_spec_source_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<PreparedTermBuildPlan>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        match &mut self
            .selected_match_spec_test
            .as_mut()
            .expect("validated holder")
            .holder_mut()
            .stage
        {
            SelectedMatchSpecStage::Evaluating { workspace, .. } => {
                Ok(workspace.take_source_build())
            }
            _ => Ok(None),
        }
    }

    /// Restore an allocation-refused normalization plan to the same stage.
    #[doc(hidden)]
    pub fn restore_match_spec_source_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        match &mut self
            .selected_match_spec_test
            .as_mut()
            .expect("validated holder")
            .holder_mut()
            .stage
        {
            SelectedMatchSpecStage::Evaluating { workspace, .. } => workspace
                .restore_source_build(plan)
                .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection),
            _ => Err(SelectedMatchSpecSourceFailure::StaleRequest),
        }
    }

    /// Accept execution-source materialization under the original request.
    #[doc(hidden)]
    pub fn finish_match_spec_source_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        source: OwnedTerm,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        match &mut self
            .selected_match_spec_test
            .as_mut()
            .expect("validated holder")
            .holder_mut()
            .stage
        {
            SelectedMatchSpecStage::Evaluating { workspace, .. } => workspace
                .finish_source_build(source)
                .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection),
            _ => Err(SelectedMatchSpecSourceFailure::StaleRequest),
        }
    }

    /// Withdraw the exact literal plan awaiting an off-VM owned build.
    #[doc(hidden)]
    pub fn take_selected_match_spec_literal_plan(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<PreparedTermBuildPlan>, SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| semantic.take_literal_plan())?
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Restore a literal plan after an owned allocation refusal.
    #[doc(hidden)]
    pub fn restore_selected_match_spec_literal_plan(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| {
            semantic.restore_literal_plan(plan)
        })?
        .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Publish one exact literal value into the semantic request.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_literal_source(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        source: OwnedTerm,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.with_selected_match_spec_semantic(request, |semantic| {
            semantic.finish_literal_source(source)
        })?
        .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    fn with_match_spec_primitive<R>(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        use_primitive: impl FnOnce(&mut SelectedCallTracePrimitive) -> R,
    ) -> Result<R, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Ok(use_primitive(primitive))
    }

    /// Reserve all operand seats before withdrawing the original semantic call.
    #[doc(hidden)]
    pub fn prepare_selected_match_spec_primitive(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        nil: ProcessWord,
    ) -> Result<bool, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            semantic: Some(semantic),
            primitive,
            ..
        } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Ok(false);
        };
        if primitive.is_some() {
            return Ok(true);
        }
        let Some(count) = semantic.expression_primitive_argument_count() else {
            return Ok(false);
        };
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(count)
            .map_err(|_| SelectedMatchSpecSourceFailure::Storage)?;
        let primitive_spare = crate::resident::ets::ReservedRetirementBox::<
            SelectedCallTracePrimitive,
        >::try_reserve()
        .map_err(|_| SelectedMatchSpecSourceFailure::Storage)?;
        arguments.resize(count, nil);
        let call = semantic
            .take_expression_primitive()
            .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?;
        *primitive = Some(SelectedCallTracePrimitiveBox(primitive_spare.fill(
            SelectedCallTracePrimitive {
                opcode: call.opcode,
                sources: call.arguments,
                arguments,
                next: 0,
                invoked: false,
                once_plan: None,
                scalar_result: None,
                result: None,
            },
        )));
        Ok(true)
    }

    /// Borrow the next retained source without advancing its process seat.
    #[doc(hidden)]
    pub fn selected_match_spec_primitive_operand(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<OwnedTerm>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Ok(primitive.sources.get(primitive.next).cloned())
    }

    /// Publish one imported operand into its exact inventoried seat.
    #[doc(hidden)]
    pub fn install_selected_match_spec_primitive_operand(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        let mut built = built;
        self.with_match_spec_primitive(request, |primitive| {
            if primitive.invoked {
                return Err(SelectedMatchSpecSourceFailure::StaleRequest);
            }
            let literal_area_admissions = built.take_literal_area_admission_custody();
            built.publish_into(
                primitive
                    .arguments
                    .get_mut(primitive.next)
                    .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?,
            );
            primitive.next += 1;
            drop(literal_area_admissions);
            Ok(())
        })?
    }

    /// Inspect the canonical selected opcode after its arguments are admitted.
    #[doc(hidden)]
    pub fn selected_match_spec_primitive_opcode(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<dreamvm_ets::SelectedTraceCallOpcode, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Ok(primitive.opcode)
    }

    /// Admit a special opcode once before reading VM or process state. The
    /// original argument seats remain rooted until its result is installed.
    #[doc(hidden)]
    pub fn begin_selected_match_spec_special(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.with_match_spec_primitive(request, |primitive| {
            if primitive.invoked || primitive.next != primitive.arguments.len() {
                return Err(SelectedMatchSpecSourceFailure::StaleRequest);
            }
            primitive.invoked = true;
            Ok(())
        })?
    }

    /// Validate the fake `set_tcw` operand without changing the VM flag.
    #[doc(hidden)]
    pub fn selected_match_spec_control_word_value(
        &self,
        request: &SelectedMatchSpecSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<Option<u32>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        let word = *primitive
            .arguments
            .first()
            .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?;
        scope
            .with_term_ref(word, |value| value.integer_sign_magnitude())
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)?
            .map(|value| match value {
                dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(value) => {
                    u32::try_from(value).ok()
                }
                _ => None,
            })
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// OTP's fake setter reads the Name operand with seq_trace:info/1.
    /// The selected evaluator gathers operands in source order, even though
    /// OTP evaluates Value before Name and reads Name from its stack top.
    #[doc(hidden)]
    pub fn selected_match_spec_fake_seq_operation(
        &self,
        request: &SelectedMatchSpecSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<
        Result<dreamvm_process::process_bif::SelectedSeqTraceOperation, ExceptionSpec>,
        SelectedMatchSpecSourceFailure,
    > {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        let word = *primitive
            .arguments
            .first()
            .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?;
        let arguments = [word];
        let backend = ResidentStatelessBifTermBackend {
            arguments: &arguments,
            scope: std::cell::RefCell::new(scope),
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        Ok(dreamvm_bif_erlang::seq_trace::selected_seq_trace_operation(
            args, false,
        ))
    }

    /// Route an action through the selected trace-session parser with OTP's
    /// implicit legacy session, retaining the original operand seats.
    #[doc(hidden)]
    pub fn selected_match_spec_action_start(
        &self,
        request: &SelectedMatchSpecSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        vm: &dreamvm_bif_erlang::vm_registries::VmRegistries,
        expected_generation: u64,
        action: dreamvm_bif_erlang::trace::SelectedMatchTraceAction,
    ) -> Result<
        Result<dreamvm_error::YieldingBifStart, ExceptionSpec>,
        SelectedMatchSpecSourceFailure,
    > {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        let backend = ResidentStatelessBifTermBackend {
            arguments: &primitive.arguments,
            scope: std::cell::RefCell::new(scope),
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        Ok(dreamvm_bif_erlang::trace::selected_match_trace_start(
            vm,
            dreamvm_trace::registry::SESSION_DEFAULT,
            expected_generation,
            &self.pid,
            action,
            args,
        ))
    }

    /// Invoke the same native semantic backend as selected call tracing.
    #[doc(hidden)]
    pub fn invoke_selected_match_spec_primitive(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
    ) -> Result<Option<ResidentStatelessBifInvocation>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Self::invoke_selected_semantic_primitive(primitive, &mut self.fcalls, scope, table)
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }

    /// Finish a scalar/alias terminal through the original evaluator request.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_primitive_owned(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        result: Result<OwnedTerm, ()>,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            semantic: Some(semantic),
            primitive,
            ..
        } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        if !primitive
            .as_ref()
            .is_some_and(|primitive| primitive.invoked)
        {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        semantic
            .finish_expression_primitive(result)
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)?;
        *primitive = None;
        Ok(())
    }

    /// Resolve a direct alias from the original retained operand source.
    #[doc(hidden)]
    pub fn selected_match_spec_primitive_argument_source(
        &self,
        request: &SelectedMatchSpecSourceRequest,
        index: usize,
    ) -> Result<OwnedTerm, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        primitive
            .sources
            .get(index)
            .cloned()
            .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)
    }

    /// Keep a once-completed rootless build across destination refusal.
    #[doc(hidden)]
    pub fn take_selected_match_spec_primitive_plan(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<PreparedTermBuildPlan>, SelectedMatchSpecSourceFailure> {
        self.with_match_spec_primitive(request, |primitive| primitive.once_plan.take())
    }

    /// Restore a refused rootless primitive result without replaying the BIF.
    #[doc(hidden)]
    pub fn restore_selected_match_spec_primitive_plan(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.with_match_spec_primitive(request, |primitive| {
            if !primitive.invoked || primitive.once_plan.is_some() || primitive.result.is_some() {
                return Err(SelectedMatchSpecSourceFailure::StaleRequest);
            }
            primitive.once_plan = Some(plan);
            Ok(())
        })?
    }

    /// Pin only one admitted primitive operand for a terminal build lease.
    #[doc(hidden)]
    pub fn pin_selected_match_spec_primitive_operand(
        &self,
        request: &SelectedMatchSpecSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        index: usize,
    ) -> Result<RegionSetPinnedTerm, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        let word = *primitive
            .arguments
            .get(index)
            .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?;
        scope
            .with_term_ref(word, |value| {
                dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
            })
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)?
            .map_err(|_| SelectedMatchSpecSourceFailure::SourceProjection)
    }
    /// Transfer one retained native yielding primitive into the sole process slab.
    #[doc(hidden)]
    pub fn install_selected_match_spec_primitive_yielding(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        start: dreamvm_error::YieldingBifStart,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        if self.yielding_bif.is_some() {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        let generation = self
            .next_yielding_bif_generation
            .ok_or(SelectedMatchSpecSourceFailure::Storage)?;
        let nil = self.nil_word;
        let primitive = match &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        {
            SelectedMatchSpecStage::Evaluating {
                primitive: Some(primitive),
                ..
            } => primitive,
            _ => return Err(SelectedMatchSpecSourceFailure::StaleRequest),
        };
        if primitive.result.is_some() || primitive.next != primitive.arguments.len() {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        let mut candidate =
            ResidentYieldingBif::prepare(generation, start, &primitive.arguments, None, nil)
                .map_err(|_| SelectedMatchSpecSourceFailure::Storage)?;
        primitive.invoked = true;
        candidate.match_spec_origin = Some((request.generation, request.resume_ip));
        primitive.result = Some(SelectedCallTraceSource::Building(nil));
        primitive.arguments.clear();
        self.next_yielding_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.yielding_bif = Some(candidate);
        Ok(())
    }

    /// Whether the sole resident yielding continuation belongs to match-spec test.
    #[doc(hidden)]
    pub fn resident_yielding_is_match_spec_test(&self) -> bool {
        self.yielding_bif
            .as_ref()
            .is_some_and(|wrapper| wrapper.match_spec_origin.is_some())
    }

    /// Treat a selected primitive guard exception as a rejected expression.
    #[doc(hidden)]
    pub fn publish_selected_match_spec_yielding_exception(
        &mut self,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let Some((generation, resume_ip)) = self
            .yielding_bif
            .as_ref()
            .and_then(|wrapper| wrapper.match_spec_origin)
        else {
            return Ok(false);
        };
        let holder = self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .filter(|holder| {
                holder.generation == generation
                    && holder.resume_ip == resume_ip
                    && self.ip == resume_ip
            })
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let SelectedMatchSpecStage::Evaluating {
            semantic: Some(semantic),
            primitive,
            ..
        } = &mut holder.stage
        else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        semantic
            .finish_expression_primitive(Err(()))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        *primitive = None;
        Ok(true)
    }

    /// Move the selected native return from Building to bounded detachment.
    #[doc(hidden)]
    pub fn complete_selected_match_spec_yielding_result(
        &mut self,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let Some((generation, resume_ip)) = self
            .yielding_bif
            .as_ref()
            .and_then(|wrapper| wrapper.match_spec_origin)
        else {
            return Ok(());
        };
        let holder = self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .filter(|holder| {
                holder.generation == generation
                    && holder.resume_ip == resume_ip
                    && self.ip == resume_ip
            })
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &mut holder.stage
        else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        let Some(SelectedCallTraceSource::Building(root)) = primitive.result.take() else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        primitive.result = Some(SelectedCallTraceSource::AwaitingDetach(root));
        Ok(())
    }

    /// Withdraw the currently sealed terminal plan without reconstructing it.
    #[doc(hidden)]
    pub fn take_selected_match_spec_terminal_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<SelectedMatchSpecTerminalBuild>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Ok(None);
        };
        let (kind, owned, plan) = match &mut render.phase {
            MatchSpecDiagnosticPhase::Building { owned, plan } => {
                (SelectedMatchSpecTerminalBuildKind::Diagnostic, owned, plan)
            }
            MatchSpecDiagnosticPhase::List { owned, plan } => {
                (SelectedMatchSpecTerminalBuildKind::ListCell, owned, plan)
            }
            MatchSpecDiagnosticPhase::Final { owned, plan } => {
                (SelectedMatchSpecTerminalBuildKind::Final, owned, plan)
            }
            _ => return Ok(None),
        };
        match (owned.take(), plan.take()) {
            (Some(owned), Some(plan)) => {
                Ok(Some(SelectedMatchSpecTerminalBuild { kind, owned, plan }))
            }
            (owned_value, plan_value) => {
                *owned = owned_value;
                *plan = plan_value;
                Ok(None)
            }
        }
    }

    /// Restore the exact sealed plan after a source or destination refusal.
    #[doc(hidden)]
    pub fn restore_selected_match_spec_terminal_build(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        build: SelectedMatchSpecTerminalBuild,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        let (kind, owned, plan) = match &mut render.phase {
            MatchSpecDiagnosticPhase::Building { owned, plan } => {
                (SelectedMatchSpecTerminalBuildKind::Diagnostic, owned, plan)
            }
            MatchSpecDiagnosticPhase::List { owned, plan } => {
                (SelectedMatchSpecTerminalBuildKind::ListCell, owned, plan)
            }
            MatchSpecDiagnosticPhase::Final { owned, plan } => {
                (SelectedMatchSpecTerminalBuildKind::Final, owned, plan)
            }
            _ => return Err(SelectedMatchSpecSourceFailure::StaleRequest),
        };
        if kind != build.kind || owned.is_some() || plan.is_some() {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        *owned = Some(build.owned);
        *plan = Some(build.plan);
        Ok(())
    }

    /// Publish one completed source-free diagnostic or list-cell node.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_terminal_owned(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        kind: SelectedMatchSpecTerminalBuildKind,
        source: OwnedTerm,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        match (kind, &render.phase) {
            (
                SelectedMatchSpecTerminalBuildKind::Diagnostic,
                MatchSpecDiagnosticPhase::Building {
                    owned: None,
                    plan: None,
                },
            ) => {
                render.built.push(source);
                render.index += 1;
                render.phase = MatchSpecDiagnosticPhase::Next;
            }
            (
                SelectedMatchSpecTerminalBuildKind::ListCell,
                MatchSpecDiagnosticPhase::List {
                    owned: None,
                    plan: None,
                },
            ) => {
                render.list_tail = source;
                render.list_next = render
                    .list_next
                    .checked_sub(1)
                    .ok_or(SelectedMatchSpecSourceFailure::StaleRequest)?;
                render.phase = MatchSpecDiagnosticPhase::List {
                    owned: None,
                    plan: None,
                };
            }
            _ => return Err(SelectedMatchSpecSourceFailure::StaleRequest),
        }
        Ok(())
    }

    /// Commit the final built result into X0, leaving IP advancement to the
    /// original exact call-site intercept after this scheduler transaction.
    #[doc(hidden)]
    pub fn install_selected_match_spec_final_result(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        if !matches!(
            render.phase,
            MatchSpecDiagnosticPhase::Final {
                owned: None,
                plan: None,
            }
        ) {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        let mut built = built;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(&mut self.x_regs[0]);
        render.phase = MatchSpecDiagnosticPhase::Installed;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Borrow the exact original syntax node selected by the diagnostic index.
    #[doc(hidden)]
    pub fn selected_match_spec_diagnostic_source(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<Option<dreamvm_term::OwnedTermNodeSource>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder")
            .stage
        else {
            return Ok(None);
        };
        Ok(match &render.phase {
            MatchSpecDiagnosticPhase::Source(source) => Some(source.clone()),
            _ => None,
        })
    }

    /// Install the imported term printer source into one inventoried seat.
    #[doc(hidden)]
    pub fn install_selected_match_spec_diagnostic_source(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        built: dreamvm_gc::ProcessBuiltTerm,
        nil: ProcessWord,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        if !matches!(render.phase, MatchSpecDiagnosticPhase::Source(_)) {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        let mut word = nil;
        let mut built = built;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(&mut word);
        render.phase = MatchSpecDiagnosticPhase::SourceWord(word);
        drop(literal_area_admissions);
        Ok(())
    }

    /// Return a fixed canonical printer byte prefix through its exact holder.
    #[doc(hidden)]
    pub fn publish_selected_match_spec_diagnostic_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let (generation, resume_ip, index) = self
            .yielding_bif
            .as_ref()
            .and_then(|wrapper| wrapper.match_spec_diagnostic_origin)
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let holder = self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .filter(|holder| {
                holder.generation == generation
                    && holder.resume_ip == resume_ip
                    && self.ip == resume_ip
            })
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut holder.stage else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        if render.index != index || !matches!(render.phase, MatchSpecDiagnosticPhase::Printing) {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }
        let bytes = dreamvm_bif_erlang::MatchSpecDiagnosticBytes::from_prefix(bytes)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        render.phase = MatchSpecDiagnosticPhase::PrintedTerm(bytes);
        Ok(())
    }

    // Retain the inline, move-only terminal error across diagnostic admission.
    #[allow(clippy::result_large_err)]
    fn start_selected_match_spec_diagnostic_print(&mut self) -> Result<(), InterpError> {
        if self.yielding_bif.is_some() {
            return Err(InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::StaleRequest,
            ));
        }
        let generation =
            self.next_yielding_bif_generation
                .ok_or(InterpError::SelectedMatchSpecSourceFailed(
                    SelectedMatchSpecSourceFailure::Storage,
                ))?;
        let holder = self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .ok_or(InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::StaleRequest,
            ))?;
        let SelectedMatchSpecStage::Terminal { render, .. } = &mut holder.stage else {
            return Err(InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::StaleRequest,
            ));
        };
        let MatchSpecDiagnosticPhase::SourceWord(source) = &render.phase else {
            return Err(InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::StaleRequest,
            ));
        };
        let mut candidate = ResidentYieldingBif::prepare(
            generation,
            dreamvm_bif_erlang::selected_match_spec_diagnostic_start(),
            &[*source],
            None,
            self.nil_word,
        )
        .map_err(|_| {
            InterpError::SelectedMatchSpecSourceFailed(SelectedMatchSpecSourceFailure::Storage)
        })?;
        candidate.match_spec_diagnostic_origin =
            Some((holder.generation, holder.resume_ip, render.index));
        render.phase = MatchSpecDiagnosticPhase::Printing;
        self.next_yielding_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.yielding_bif = Some(candidate);
        Ok(())
    }

    /// Request original-argument or primitive-result detachment without replay.
    #[doc(hidden)]
    pub fn selected_match_spec_source_request(&self) -> Option<SelectedMatchSpecSourceRequest> {
        let holder = self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)?;
        if matches!(
            &holder.stage,
            SelectedMatchSpecStage::Evaluating {
                primitive: Some(primitive),
                ..
            } if primitive.invoked
                && matches!(primitive.result, Some(SelectedCallTraceSource::Building(_)))
        ) {
            return None;
        }
        let primitive_result = matches!(&holder.stage,
            SelectedMatchSpecStage::Evaluating { primitive: Some(primitive), .. }
                if matches!(primitive.result,
                    Some(SelectedCallTraceSource::AwaitingDetach(_)
                        | SelectedCallTraceSource::Detaching(_))));
        let terminal_pending = matches!(&holder.stage,
        SelectedMatchSpecStage::Terminal { render, .. }
            if matches!(render.phase,
                MatchSpecDiagnosticPhase::Source(_)
                | MatchSpecDiagnosticPhase::Building {
                    owned: Some(_),
                    plan: Some(_),
                }
                | MatchSpecDiagnosticPhase::List {
                    owned: Some(_),
                    plan: Some(_),
                }
                | MatchSpecDiagnosticPhase::Final {
                    owned: Some(_),
                    plan: Some(_),
                }));
        let pending = matches!(&holder.stage,
            SelectedMatchSpecStage::Evaluating { workspace, .. } if workspace.source_build_pending())
            || terminal_pending
            || primitive_result
            || matches!(
                holder.stage,
                SelectedMatchSpecStage::AwaitingDetach | SelectedMatchSpecStage::Detaching(_)
            )
            // After the evaluator's primitive is moved into the rooted
            // holder, its semantic request is no longer pending. Keep
            // servicing operand admission and the retained once-only result.
            || matches!(&holder.stage,
                SelectedMatchSpecStage::Evaluating { primitive: Some(_), .. })
            || matches!(&holder.stage,
                SelectedMatchSpecStage::Evaluating { semantic: Some(semantic), .. }
                    if semantic.expression_service_pending()
                        || semantic.literal_plan_pending()
                        || semantic.map_finish_pending());
        pending.then_some(SelectedMatchSpecSourceRequest {
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            primitive_result,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Whether this exact service request owns the result or diagnostic terminal.
    #[doc(hidden)]
    pub fn selected_match_spec_terminal_pending(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<bool, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        Ok(matches!(
            self.selected_match_spec_test
                .as_ref()
                .map(SelectedMatchSpecOwner::holder)
                .expect("validated holder")
                .stage,
            SelectedMatchSpecStage::Terminal { .. }
        ))
    }

    /// True when the exact service request owns a pending primitive result.
    #[doc(hidden)]
    pub const fn selected_match_spec_source_is_primitive_result(
        request: &SelectedMatchSpecSourceRequest,
    ) -> bool {
        request.primitive_result
    }

    fn match_spec_source_slot_mut(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<&mut Option<SelectedCallTraceSource>, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        if !request.primitive_result {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        let SelectedMatchSpecStage::Evaluating {
            primitive: Some(primitive),
            ..
        } = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Ok(&mut primitive.result)
    }

    /// Publish a completed native primitive into one retained result root.
    #[doc(hidden)]
    pub fn install_selected_match_spec_primitive_result(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        built: dreamvm_gc::ProcessBuiltTerm,
        nil: ProcessWord,
    ) -> Result<(), SelectedMatchSpecSourceFailure> {
        let mut built = built;
        self.with_match_spec_primitive(request, |primitive| {
            if !primitive.invoked || primitive.result.is_some() {
                return Err(SelectedMatchSpecSourceFailure::StaleRequest);
            }
            let mut root = nil;
            let literal_area_admissions = built.take_literal_area_admission_custody();
            built.publish_into(&mut root);
            primitive.result = Some(SelectedCallTraceSource::AwaitingDetach(root));
            drop(literal_area_admissions);
            Ok(())
        })?
    }

    /// Whether the exact request already owns its detached root cohort.
    #[doc(hidden)]
    pub fn selected_match_spec_detach_installed(
        &self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<bool, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        if request.primitive_result {
            let SelectedMatchSpecStage::Evaluating {
                primitive: Some(primitive),
                ..
            } = &self
                .selected_match_spec_test
                .as_ref()
                .map(SelectedMatchSpecOwner::holder)
                .expect("validated holder")
                .stage
            else {
                return Err(SelectedMatchSpecSourceFailure::StaleRequest);
            };
            return Ok(matches!(
                primitive.result,
                Some(SelectedCallTraceSource::Detaching(_))
            ));
        }
        Ok(matches!(
            self.selected_match_spec_test
                .as_ref()
                .map(SelectedMatchSpecOwner::holder)
                .expect("validated holder")
                .stage,
            SelectedMatchSpecStage::Detaching(_)
        ))
    }

    /// Withdraw a ready cohort session for one completed source publication.
    #[doc(hidden)]
    pub fn take_selected_match_spec_detach(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, SelectedMatchSpecSourceFailure>
    {
        self.validate_match_spec_source_request(request)?;
        if request.primitive_result {
            let slot = self.match_spec_source_slot_mut(request)?;
            return match slot.take() {
                Some(SelectedCallTraceSource::Detaching(detach)) => Ok(detach),
                other => {
                    *slot = other;
                    Err(SelectedMatchSpecSourceFailure::StaleRequest)
                }
            };
        }
        let holder = self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder");
        let stage = core::mem::replace(&mut holder.stage, SelectedMatchSpecStage::AwaitingDetach);
        match stage {
            SelectedMatchSpecStage::Detaching(detach) => Ok(detach),
            stage => {
                holder.stage = stage;
                Err(SelectedMatchSpecSourceFailure::StaleRequest)
            }
        }
    }

    /// Start one bounded detach of the original spec and against term.
    #[doc(hidden)]
    pub fn start_selected_match_spec_detach(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        SelectedMatchSpecSourceFailure,
    > {
        self.validate_match_spec_source_request(request)?;
        if request.primitive_result {
            let root = match self.match_spec_source_slot_mut(request)?.as_ref() {
                Some(SelectedCallTraceSource::AwaitingDetach(root)) => *root,
                _ => return Err(SelectedMatchSpecSourceFailure::StaleRequest),
            };
            let detach = match heap_scope.start_owned_term_cohort_detach(lease, vec![root]) {
                Ok(detach) => detach,
                Err(failure) => return Ok(Err(failure)),
            };
            *self.match_spec_source_slot_mut(request)? =
                Some(SelectedCallTraceSource::Detaching(detach));
            return Ok(Ok(()));
        }
        let holder = self
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
            .expect("validated holder");
        if !matches!(holder.stage, SelectedMatchSpecStage::AwaitingDetach) {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        }
        let sources = [
            *self
                .x_regs
                .get(1)
                .ok_or(SelectedMatchSpecSourceFailure::SourceUnavailable)?,
            *self
                .x_regs
                .first()
                .ok_or(SelectedMatchSpecSourceFailure::SourceUnavailable)?,
        ];
        let detach = match heap_scope.start_owned_term_cohort_detach(lease, Vec::from(sources)) {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        self.selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage = SelectedMatchSpecStage::Detaching(detach);
        Ok(Ok(()))
    }

    /// Lend the retained source session to the full running root inventory.
    #[doc(hidden)]
    pub fn with_selected_match_spec_detach_mut<R>(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, SelectedMatchSpecSourceFailure> {
        self.validate_match_spec_source_request(request)?;
        if request.primitive_result {
            let Some(SelectedCallTraceSource::Detaching(detach)) =
                self.match_spec_source_slot_mut(request)?.as_mut()
            else {
                return Err(SelectedMatchSpecSourceFailure::StaleRequest);
            };
            return Ok(use_detach(detach));
        }
        let SelectedMatchSpecStage::Detaching(detach) = &mut self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder")
            .stage
        else {
            return Err(SelectedMatchSpecSourceFailure::StaleRequest);
        };
        Ok(use_detach(detach))
    }

    /// Move a completed cohort into the canonical selected ETS pipeline.
    #[doc(hidden)]
    pub fn finish_selected_match_spec_detach(
        &mut self,
        request: &SelectedMatchSpecSourceRequest,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<
        (),
        (
            SelectedMatchSpecSourceFailure,
            dreamvm_term::OwnedTermCohort,
        ),
    > {
        if let Err(error) = self.validate_match_spec_source_request(request) {
            return Err((error, cohort));
        }
        if request.primitive_result {
            if cohort.len() != 1
                || !matches!(
                    &self
                        .selected_match_spec_test
                        .as_ref()
                        .map(SelectedMatchSpecOwner::holder)
                        .expect("validated holder")
                        .stage,
                    SelectedMatchSpecStage::Evaluating {
                        semantic: Some(_),
                        primitive: Some(primitive),
                        ..
                    } if primitive.invoked && primitive.result.is_none()
                )
            {
                return Err((SelectedMatchSpecSourceFailure::StaleRequest, cohort));
            }
            let source = cohort
                .into_terms()
                .next()
                .expect("one detached primitive result");
            let SelectedMatchSpecStage::Evaluating {
                semantic: Some(semantic),
                primitive,
                ..
            } = &mut self
                .selected_match_spec_test
                .as_mut()
                .map(SelectedMatchSpecOwner::holder_mut)
                .expect("validated holder")
                .stage
            else {
                unreachable!("the validated match-spec result retained its stage");
            };
            semantic
                .finish_expression_primitive(Ok(source))
                .unwrap_or_else(|_| {
                    unreachable!("a completed native result matches its evaluator request")
                });
            *primitive = None;
            return Ok(());
        }
        // `take_selected_match_spec_detach` replaces the Detaching stage with
        // AwaitingDetach while the completed session is owned by the running
        // root inventory. Publication is still part of that same transaction.
        if !matches!(
            self.selected_match_spec_test
                .as_ref()
                .map(SelectedMatchSpecOwner::holder)
                .expect("validated holder")
                .stage,
            SelectedMatchSpecStage::AwaitingDetach
        ) || cohort.len() != 2
        {
            return Err((SelectedMatchSpecSourceFailure::StaleRequest, cohort));
        }
        let Ok(workspace_spare) = crate::resident::ets::ReservedRetirementBox::<
            SelectedMatchSpecTestWorkspace,
        >::try_reserve() else {
            return Err((SelectedMatchSpecSourceFailure::Storage, cohort));
        };
        let mut detached = cohort.into_terms();
        let source = detached.next().expect("two-source detach retains spec");
        let against = detached.next().expect("two-source detach retains against");
        let holder = self
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("validated holder");
        holder.stage = SelectedMatchSpecStage::Evaluating {
            against,
            workspace: SelectedMatchSpecWorkspaceBox(workspace_spare.fill(
                SelectedMatchSpecTestWorkspace::new(source, holder.dialect, 0),
            )),
            semantic: None,
            primitive: None,
            source_cache: selected_call_trace::SourceCache::default(),
            result: None,
        };
        Ok(())
    }
}

impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    // Semantic service carries the exact move-only scheduler handoff inline.
    #[allow(clippy::result_large_err)]
    fn advance_selected_match_spec_semantic(&mut self) -> Result<(), InterpError> {
        let holder = self
            .process
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("admitted holder");
        let semantic_spare = &mut holder.semantic_spare;
        let SelectedMatchSpecStage::Evaluating {
            workspace,
            semantic,
            source_cache,
            result,
            ..
        } = &mut holder.stage
        else {
            return Ok(());
        };
        let Some(source) = semantic.as_mut() else {
            return Ok(());
        };
        let evaluator = workspace
            .evaluator()
            .ok_or(InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::SourceProjection,
            ))?;
        let no_caller = None;
        let no_line = None;
        let no_frames = [];
        let budget = usize::try_from(self.process.fcalls.max(1))
            .unwrap_or(1)
            .min(64);
        let progress = source.resume(
            evaluator,
            source_cache,
            selected_call_trace::ExpressionContext {
                tracee: &self.process.pid,
                caller: &no_caller,
                dump: &[],
                caller_line: &no_line,
                stack_frames: &no_frames,
            },
            budget,
        );
        match progress {
            Ok(selected_call_trace::Progress::Rejected { work_charged, .. }) => {
                self.process.fcalls = self
                    .process
                    .fcalls
                    .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                Err(InterpError::SelectedMatchSpecSourceFailed(
                    SelectedMatchSpecSourceFailure::SourceProjection,
                ))
            }
            Ok(selected_call_trace::Progress::Pending {
                work_charged,
                allocation_retry,
            }) => {
                self.process.fcalls = self
                    .process
                    .fcalls
                    .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry,
                })
            }
            Ok(selected_call_trace::Progress::Rootless {
                work_charged,
                request,
            }) => {
                self.process.fcalls = self
                    .process
                    .fcalls
                    .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                workspace
                    .accept_reply(request.reply_rejected())
                    .map_err(|_| {
                        InterpError::SelectedMatchSpecSourceFailed(
                            SelectedMatchSpecSourceFailure::SourceProjection,
                        )
                    })?;
                *semantic_spare = semantic
                    .take()
                    .map(|boxed| crate::resident::ets::ReservedRetirementBox::recycle(boxed.0));
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                })
            }
            Ok(selected_call_trace::Progress::Ready {
                work_charged,
                reply,
            }) => {
                self.process.fcalls = self
                    .process
                    .fcalls
                    .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                *result = source.take_body_result();
                workspace.accept_reply(reply).map_err(|_| {
                    InterpError::SelectedMatchSpecSourceFailed(
                        SelectedMatchSpecSourceFailure::SourceProjection,
                    )
                })?;
                *semantic_spare = semantic
                    .take()
                    .map(|boxed| crate::resident::ets::ReservedRetirementBox::recycle(boxed.0));
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                })
            }
            Err(_) => Err(InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::SourceProjection,
            )),
        }
    }

    // Terminal refusal must retain its original inline owner without allocation.
    #[allow(clippy::result_large_err)]
    fn finish_selected_match_spec_terminal(
        &mut self,
        site: DispatchSite,
        _destination_arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        let resume_ip = self.process.ip;
        let service = |retry| InterpError::SelectedTraceSemanticService {
            resume_ip,
            allocation_retry: retry,
        };
        let source_error = || {
            InterpError::SelectedMatchSpecSourceFailed(
                SelectedMatchSpecSourceFailure::SourceProjection,
            )
        };
        let Some(holder) = self
            .process
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
        else {
            return Err(source_error());
        };
        let SelectedMatchSpecStage::Terminal {
            outcome,
            report,
            result,
            render,
        } = &mut holder.stage
        else {
            return Err(source_error());
        };
        let render = &mut **render;
        match &mut render.phase {
            MatchSpecDiagnosticPhase::Next => {
                if render.index == report.diagnostics.len() {
                    render.list_next = render.built.len();
                    render.phase = MatchSpecDiagnosticPhase::List {
                        owned: None,
                        plan: None,
                    };
                    return Err(service(false));
                }
                let diagnostic = report
                    .diagnostics
                    .get(render.index)
                    .ok_or_else(source_error)?;
                render.phase = if let Some(node) = diagnostic.source_node {
                    MatchSpecDiagnosticPhase::Scanning(
                        report
                            .diagnostic_node_cursor(node)
                            .map_err(|_| source_error())?,
                    )
                } else {
                    MatchSpecDiagnosticPhase::MessageBytes(
                        dreamvm_bif_erlang::format_match_spec_diagnostic_bytes(
                            diagnostic.template,
                            None,
                            diagnostic.number,
                        )
                        .map_err(|_| source_error())?,
                    )
                };
                Err(service(false))
            }
            MatchSpecDiagnosticPhase::Scanning(cursor) => {
                let budget = usize::try_from(self.process.fcalls.max(1))
                    .unwrap_or(1)
                    .min(64);
                let progress = cursor.resume(budget).map_err(|_| source_error())?;
                match progress {
                    SelectedMatchSpecDiagnosticNodeProgress::Pending { work_charged } => {
                        self.process
                            .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                        Err(service(false))
                    }
                    SelectedMatchSpecDiagnosticNodeProgress::NeedCapacity {
                        work_charged,
                        required,
                    } => {
                        let retry = cursor.reserve_capacity(required).is_err();
                        self.process
                            .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                        Err(service(retry))
                    }
                    SelectedMatchSpecDiagnosticNodeProgress::Ready {
                        work_charged,
                        source,
                    } => {
                        render.phase = MatchSpecDiagnosticPhase::Source(source);
                        self.process
                            .charge_reductions(u32::try_from(work_charged).unwrap_or(u32::MAX));
                        Err(service(false))
                    }
                }
            }
            MatchSpecDiagnosticPhase::SourceWord(_) => {
                self.process.start_selected_match_spec_diagnostic_print()?;
                Err(InterpError::ResidentYieldingBifReady)
            }
            MatchSpecDiagnosticPhase::PrintedTerm(bytes) => {
                let diagnostic = report
                    .diagnostics
                    .get(render.index)
                    .ok_or_else(source_error)?;
                render.phase = MatchSpecDiagnosticPhase::MessageBytes(
                    dreamvm_bif_erlang::format_match_spec_diagnostic_bytes(
                        diagnostic.template,
                        Some(bytes.as_bytes()),
                        diagnostic.number,
                    )
                    .map_err(|_| source_error())?,
                );
                Err(service(false))
            }
            MatchSpecDiagnosticPhase::MessageBytes(bytes) => {
                if render.built.try_reserve(1).is_err() {
                    return Err(service(true));
                }
                let severity = report
                    .diagnostics
                    .get(render.index)
                    .ok_or_else(source_error)?
                    .severity;
                let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let mut list = builder.nil()?;
                    for byte in bytes.as_bytes().iter().rev().copied() {
                        let value = builder.small(i64::from(byte))?;
                        list = builder.cons(value, list)?;
                    }
                    let tag = builder.atom(erly_symbols::Atom::known(match severity {
                        SelectedMatchSpecLintSeverity::Error => "error",
                        SelectedMatchSpecLintSeverity::Warning => "warning",
                    }))?;
                    let result = builder.tuple(&[tag, list])?;
                    builder.select_result(result)
                })
                .map_err(|_| service(true))?;
                render.phase = MatchSpecDiagnosticPhase::Building {
                    owned: Some(Vec::new()),
                    plan: Some(plan),
                };
                Err(service(false))
            }
            MatchSpecDiagnosticPhase::List { owned, plan } => {
                if owned.is_none() && plan.is_none() {
                    if render.list_next == 0 {
                        render.phase = MatchSpecDiagnosticPhase::Final {
                            owned: None,
                            plan: None,
                        };
                        return Err(service(false));
                    }
                    let head = render
                        .built
                        .get(render.list_next - 1)
                        .ok_or_else(source_error)?
                        .clone();
                    let tail = render.list_tail.clone();
                    let mut sources = Vec::new();
                    sources.try_reserve_exact(2).map_err(|_| service(true))?;
                    sources.push(head);
                    sources.push(tail);
                    let built = PreparedTermBuildPlan::build(2, |builder, roots| {
                        let head = builder.existing(
                            roots
                                .first()
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let tail = builder.existing(
                            roots
                                .get(1)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let list = builder.cons(head, tail)?;
                        builder.select_result(list)
                    })
                    .map_err(|_| service(true))?;
                    *owned = Some(sources);
                    *plan = Some(built);
                }
                Err(service(false))
            }
            MatchSpecDiagnosticPhase::Final { owned, plan } => {
                if owned.is_none() && plan.is_none() {
                    let mut sources = Vec::new();
                    let success = outcome.is_some();
                    sources
                        .try_reserve_exact(if success { 2 } else { 1 })
                        .map_err(|_| service(true))?;
                    if let Some(outcome) = outcome.as_ref() {
                        let value = if outcome.emit {
                            result.clone().unwrap_or_else(|| {
                                OwnedTerm::portable_atom(erly_symbols::Atom::known("true"))
                            })
                        } else {
                            OwnedTerm::portable_atom(erly_symbols::Atom::known("false"))
                        };
                        sources.push(value);
                    }
                    sources.push(render.list_tail.clone());
                    let return_trace = outcome.as_ref().is_some_and(|o| o.return_trace);
                    let exception_trace = outcome.as_ref().is_some_and(|o| o.exception_trace);
                    let built = PreparedTermBuildPlan::build(sources.len(), |builder, roots| {
                        let value = if success {
                            Some(
                                builder.existing(
                                    roots
                                        .first()
                                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                                )?,
                            )
                        } else {
                            None
                        };
                        let diagnostics = builder.existing(
                            roots
                                .get(usize::from(success))
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let response = if success {
                            let mut flags = builder.nil()?;
                            if exception_trace {
                                let flag =
                                    builder.atom(erly_symbols::Atom::known("exception_trace"))?;
                                flags = builder.cons(flag, flags)?;
                            }
                            if return_trace {
                                let flag =
                                    builder.atom(erly_symbols::Atom::known("return_trace"))?;
                                flags = builder.cons(flag, flags)?;
                            }
                            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                            builder.tuple(&[
                                ok,
                                value.expect("successful result has value"),
                                flags,
                                diagnostics,
                            ])?
                        } else {
                            let error = builder.atom(erly_symbols::Atom::known("error"))?;
                            builder.tuple(&[error, diagnostics])?
                        };
                        builder.select_result(response)
                    })
                    .map_err(|_| service(true))?;
                    *owned = Some(sources);
                    *plan = Some(built);
                }
                Err(service(false))
            }
            MatchSpecDiagnosticPhase::Installed => {
                if let Some(result) = self
                    .process
                    .cold
                    .as_mut_opt()
                    .and_then(|cold| cold.pending_dynamic_apply_ready_result.take())
                {
                    self.process.x_regs[0] = result;
                }
                self.process.selected_match_spec_test = None;
                self.advance_after_intercept(site.is_tail())
            }
            MatchSpecDiagnosticPhase::Printing => Err(InterpError::ResidentYieldingBifReady),
            MatchSpecDiagnosticPhase::Source(_) | MatchSpecDiagnosticPhase::Building { .. } => {
                Err(service(false))
            }
        }
    }

    // Dispatch transports the same move-only terminal and retry owner inline.
    #[allow(clippy::result_large_err)]
    pub(super) fn try_intercept_selected_match_spec_test(
        &mut self,
        site: DispatchSite,
        destination_arity: u32,
    ) -> Result<DispatchStep, InterpError> {
        let dispatch: ModuleInfoDispatchSite = site.into();
        let owner = self.cur_module.owner().dispatch_borrow();
        if let Some(holder) = self
            .process
            .selected_match_spec_test
            .as_ref()
            .map(SelectedMatchSpecOwner::holder)
        {
            if holder.resume_ip != self.process.ip
                || holder.dispatch != dispatch
                || !holder.owner.same_dispatch_owner(&owner)
            {
                return Err(InterpError::SelectedMatchSpecSourceFailed(
                    SelectedMatchSpecSourceFailure::StaleRequest,
                ));
            }
        } else {
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::SelectedMatchSpecSourceFailed(
                    SelectedMatchSpecSourceFailure::SourceUnavailable,
                ))?;
            let dialect = with_selected_resident_term(terms, self.process.x_regs[2], |value| {
                let atom = value.as_atom().map_err(|_| ())?.ok_or(())?;
                match atom.as_str() {
                    "trace" => Ok(SelectedMatchSpecLintDialect::Trace),
                    "table" => Ok(SelectedMatchSpecLintDialect::Table),
                    _ => Err(()),
                }
            });
            let dialect = match dialect {
                Ok(dialect) => dialect,
                Err(()) => {
                    trace_call_ext_intercept(
                        site.is_tail(),
                        "erlang",
                        "match_spec_test",
                        destination_arity,
                    );
                    return Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", "match_spec_test", 3)
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }
            };
            if dialect == SelectedMatchSpecLintDialect::Trace
                && !matches!(
                    with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                        value.class().map_err(|_| ())
                    }),
                    Ok(LexicalTermClass::Nil | LexicalTermClass::ListCell)
                )
            {
                trace_call_ext_intercept(
                    site.is_tail(),
                    "erlang",
                    "match_spec_test",
                    destination_arity,
                );
                return Err(self
                    .process
                    .request_bif_badarg_materialization("erlang", "match_spec_test", 3)
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            }
            let generation = self.process.next_selected_match_spec_generation.ok_or(
                InterpError::SelectedMatchSpecSourceFailed(SelectedMatchSpecSourceFailure::Storage),
            )?;
            let semantic_spare = crate::resident::ets::ReservedRetirementBox::try_reserve()
                .map_err(|_| {
                    InterpError::SelectedMatchSpecSourceFailed(
                        SelectedMatchSpecSourceFailure::Storage,
                    )
                })?;
            let render_spare =
                crate::resident::ets::ReservedRetirementBox::try_reserve().map_err(|_| {
                    InterpError::SelectedMatchSpecSourceFailed(
                        SelectedMatchSpecSourceFailure::Storage,
                    )
                })?;
            let admitted = SelectedMatchSpecOwner::try_admit(SelectedMatchSpecHolder {
                generation,
                resume_ip: self.process.ip,
                dispatch,
                owner,
                dialect,
                semantic_spare: Some(semantic_spare),
                render_spare: Some(render_spare),
                stage: SelectedMatchSpecStage::AwaitingDetach,
            })
            .map_err(InterpError::SelectedMatchSpecSourceFailed)?;
            self.process.next_selected_match_spec_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
            trace_call_ext_intercept(
                site.is_tail(),
                "erlang",
                "match_spec_test",
                destination_arity,
            );
            self.process.selected_match_spec_test = Some(admitted);
        }

        if self
            .process
            .yielding_bif
            .as_ref()
            .is_some_and(|wrapper| wrapper.match_spec_origin.is_some())
        {
            return Err(InterpError::ResidentYieldingBifReady);
        }
        self.advance_selected_match_spec_semantic()?;
        let holder = self
            .process
            .selected_match_spec_test
            .as_mut()
            .map(SelectedMatchSpecOwner::holder_mut)
            .expect("admitted holder");
        let semantic_spare = &mut holder.semantic_spare;
        let render_spare = &mut holder.render_spare;
        match &mut holder.stage {
            SelectedMatchSpecStage::AwaitingDetach | SelectedMatchSpecStage::Detaching(_) => {
                Err(InterpError::SelectedTraceSemanticService {
                    resume_ip: self.process.ip,
                    allocation_retry: false,
                })
            }
            SelectedMatchSpecStage::Evaluating {
                against,
                workspace,
                semantic,
                result,
                ..
            } => {
                if semantic.is_some() {
                    return Err(InterpError::SelectedTraceSemanticService {
                        resume_ip: self.process.ip,
                        allocation_retry: false,
                    });
                }
                let budget = usize::try_from(self.process.fcalls.max(1))
                    .unwrap_or(1)
                    .min(64);
                let progress = workspace.resume(budget);
                match progress {
                    Ok(
                        SelectedMatchSpecTestProgress::Pending { work_charged }
                        | SelectedMatchSpecTestProgress::NeedSourceBuild { work_charged },
                    ) => {
                        self.process.fcalls = self
                            .process
                            .fcalls
                            .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                        Err(InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: false,
                        })
                    }
                    Ok(SelectedMatchSpecTestProgress::NeedCompileCapacity {
                        work_charged,
                        required,
                    }) => {
                        self.process.fcalls = self
                            .process
                            .fcalls
                            .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                        let refused = workspace.reserve_compile_capacity(required).is_err();
                        Err(InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: refused,
                        })
                    }
                    Ok(SelectedMatchSpecTestProgress::NeedEvaluationCapacity {
                        work_charged,
                        required,
                    }) => {
                        self.process.fcalls = self
                            .process
                            .fcalls
                            .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                        let refused = workspace.reserve_evaluation_capacity(required).is_err();
                        Err(InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: refused,
                        })
                    }
                    Ok(SelectedMatchSpecTestProgress::NeedSemantic {
                        work_charged,
                        request,
                    }) => {
                        self.process.fcalls = self
                            .process
                            .fcalls
                            .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                        let source_request =
                            selected_call_trace::SourceRequest::new(request, against.clone())
                                .map_err(|_| {
                                    InterpError::SelectedMatchSpecSourceFailed(
                                        SelectedMatchSpecSourceFailure::SourceProjection,
                                    )
                                })?;
                        let spare = semantic_spare
                            .take()
                            .expect("pre-admitted match-spec semantic box");
                        *semantic = Some(SelectedMatchSpecSemanticBox(spare.fill(source_request)));
                        Err(InterpError::SelectedTraceSemanticService {
                            resume_ip: self.process.ip,
                            allocation_retry: false,
                        })
                    }
                    Ok(SelectedMatchSpecTestProgress::Error {
                        work_charged,
                        report,
                        ..
                    }) => {
                        self.process.fcalls = self
                            .process
                            .fcalls
                            .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                        let taken_result = result.take();
                        let render = MatchSpecDiagnosticRenderBox(
                            render_spare
                                .take()
                                .expect("pre-admitted match-spec diagnostic render box")
                                .fill(MatchSpecDiagnosticRender::new()),
                        );
                        holder.stage = SelectedMatchSpecStage::Terminal {
                            outcome: None,
                            report,
                            result: taken_result,
                            render,
                        };
                        self.finish_selected_match_spec_terminal(site, destination_arity)
                    }
                    Ok(SelectedMatchSpecTestProgress::Ready {
                        work_charged,
                        outcome,
                        report,
                    }) => {
                        self.process.fcalls = self
                            .process
                            .fcalls
                            .saturating_sub(i32::try_from(work_charged).unwrap_or(i32::MAX));
                        let taken_result = result.take();
                        let render = MatchSpecDiagnosticRenderBox(
                            render_spare
                                .take()
                                .expect("pre-admitted match-spec diagnostic render box")
                                .fill(MatchSpecDiagnosticRender::new()),
                        );
                        holder.stage = SelectedMatchSpecStage::Terminal {
                            outcome: Some(outcome),
                            report,
                            result: taken_result,
                            render,
                        };
                        self.finish_selected_match_spec_terminal(site, destination_arity)
                    }
                    Err(_) => Err(InterpError::SelectedMatchSpecSourceFailed(
                        SelectedMatchSpecSourceFailure::SourceProjection,
                    )),
                }
            }
            SelectedMatchSpecStage::Terminal { .. } => {
                self.finish_selected_match_spec_terminal(site, destination_arity)
            }
        }
    }
}

pub(crate) struct MatchSpecDiagnosticRenderOwnerFlight {
    index: usize,
    list_next: usize,
    built: Vec<OwnedTerm>,
    list_tail: OwnedTerm,
    phase: crate::resident_owner_transfer::Flight<MatchSpecDiagnosticPhase>,
}
impl crate::resident_owner_transfer::Custody for MatchSpecDiagnosticRender {
    type Flight = MatchSpecDiagnosticRenderOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<MatchSpecDiagnosticPhase>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<MatchSpecDiagnosticPhase>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (phase_forward, phase_inverse) =
            <MatchSpecDiagnosticPhase as crate::resident_owner_transfer::Custody>::prepare(
                &self.phase,
                scope,
                lease,
            )?;
        Ok(((phase_forward,), (phase_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let phase_storage =
            <MatchSpecDiagnosticPhase as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.phase,
                scope,
                lease,
            )?;
        Ok((phase_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <MatchSpecDiagnosticPhase as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.phase,
            scope,
            lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (phase_storage,) = storage;
        let MatchSpecDiagnosticRender {
            index,
            list_next,
            built,
            list_tail,
            phase,
        } = self;
        MatchSpecDiagnosticRenderOwnerFlight {
            index,
            list_next,
            built,
            list_tail,
            phase: <MatchSpecDiagnosticPhase as crate::resident_owner_transfer::Custody>::withdraw(
                phase,
                phase_storage,
            ),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (phase_storage,) = storage;
        let MatchSpecDiagnosticRenderOwnerFlight {
            index,
            list_next,
            built,
            list_tail,
            phase,
        } = source;
        MatchSpecDiagnosticRender {
            index,
            list_next,
            built,
            list_tail,
            phase: <MatchSpecDiagnosticPhase as crate::resident_owner_transfer::Custody>::restore(
                phase,
                phase_storage,
            ),
        }
    }
}

pub(crate) struct SelectedMatchSpecHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    dispatch: ModuleInfoDispatchSite,
    owner: ExecutionModuleDispatchBorrow,
    dialect: SelectedMatchSpecLintDialect,
    semantic_spare: crate::resident_owner_transfer::Flight<
        Option<crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>>,
    >,
    render_spare: crate::resident_owner_transfer::Flight<
        Option<crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>>,
    >,
    stage: crate::resident_owner_transfer::Flight<SelectedMatchSpecStage>,
}
const _: () = assert!(core::mem::size_of::<SelectedMatchSpecHolderOwnerFlight>() <= 512);
impl crate::resident_owner_transfer::Custody for SelectedMatchSpecHolder {
    type Flight = SelectedMatchSpecHolderOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>>,
        >,
        crate::resident_owner_transfer::Forward<
            Option<crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>>,
        >,
        crate::resident_owner_transfer::Forward<SelectedMatchSpecStage>,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>>,
        >,
        crate::resident_owner_transfer::Inverse<
            Option<crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>>,
        >,
        crate::resident_owner_transfer::Inverse<SelectedMatchSpecStage>,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (sem_forward, sem_inverse) = <Option<
            crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.semantic_spare, scope, lease
        )?;
        let (ren_forward, ren_inverse) = <Option<
            crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.render_spare, scope, lease
        )?;
        let (stage_forward, stage_inverse) =
            <SelectedMatchSpecStage as crate::resident_owner_transfer::Custody>::prepare(
                &self.stage,
                scope,
                lease,
            )?;
        Ok((
            (sem_forward, ren_forward, stage_forward),
            (sem_inverse, ren_inverse, stage_inverse),
        ))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let sem_storage = <Option<
            crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.semantic_spare,
            scope,
            lease,
        )?;
        let ren_storage = <Option<
            crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.render_spare,
            scope,
            lease,
        )?;
        let stage_storage =
            <SelectedMatchSpecStage as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.stage,
                scope,
                lease,
            )?;
        Ok((sem_storage, ren_storage, stage_storage))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<
            crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>,
        > as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.semantic_spare,
            scope,
            lease,
        )?;
        <Option<
            crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>,
        > as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.render_spare,
            scope,
            lease,
        )?;
        <SelectedMatchSpecStage as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stage,
            scope,
            lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (sem_storage, ren_storage, stage_storage) = storage;
        let SelectedMatchSpecHolder {
            generation,
            resume_ip,
            dispatch,
            owner,
            dialect,
            semantic_spare,
            render_spare,
            stage,
        } = self;
        SelectedMatchSpecHolderOwnerFlight {
            generation,
            resume_ip,
            dispatch,
            owner,
            dialect,
            semantic_spare: <Option<
                crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>,
            > as crate::resident_owner_transfer::Custody>::withdraw(
                semantic_spare, sem_storage
            ),
            render_spare: <Option<
                crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>,
            > as crate::resident_owner_transfer::Custody>::withdraw(
                render_spare, ren_storage
            ),
            stage: <SelectedMatchSpecStage as crate::resident_owner_transfer::Custody>::withdraw(
                stage,
                stage_storage,
            ),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (sem_storage, ren_storage, stage_storage) = storage;
        let SelectedMatchSpecHolderOwnerFlight {
            generation,
            resume_ip,
            dispatch,
            owner,
            dialect,
            semantic_spare,
            render_spare,
            stage,
        } = source;
        SelectedMatchSpecHolder {
            generation,
            resume_ip,
            dispatch,
            owner,
            dialect,
            semantic_spare: <Option<
                crate::resident::ets::ReservedRetirementBox<selected_call_trace::SourceRequest>,
            > as crate::resident_owner_transfer::Custody>::restore(
                semantic_spare, sem_storage
            ),
            render_spare: <Option<
                crate::resident::ets::ReservedRetirementBox<MatchSpecDiagnosticRender>,
            > as crate::resident_owner_transfer::Custody>::restore(
                render_spare, ren_storage
            ),
            stage: <SelectedMatchSpecStage as crate::resident_owner_transfer::Custody>::restore(
                stage,
                stage_storage,
            ),
        }
    }
}

pub(crate) struct SelectedMatchSpecOwnerOwnerFlight(
    crate::resident_owner_transfer::Flight<Box<[SelectedMatchSpecHolder; 1]>>,
);
impl crate::resident_owner_transfer::Custody for SelectedMatchSpecOwner {
    type Flight = SelectedMatchSpecOwnerOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<Box<[SelectedMatchSpecHolder; 1]>>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<Box<[SelectedMatchSpecHolder; 1]>>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) = <Box<[SelectedMatchSpecHolder; 1]> as crate::resident_owner_transfer::Custody>::prepare(&self.0, scope, lease)?;
        Ok(((f0_forward,), (f0_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage = <Box<[SelectedMatchSpecHolder; 1]> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.0, scope, lease)?;
        Ok((f0_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[SelectedMatchSpecHolder; 1]> as crate::resident_owner_transfer::Custody>::validate_restore(&source.0, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let SelectedMatchSpecOwner(f0) = self;
        SelectedMatchSpecOwnerOwnerFlight(<Box<[SelectedMatchSpecHolder; 1]> as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let SelectedMatchSpecOwnerOwnerFlight(f0) = source;
        SelectedMatchSpecOwner(
            <Box<[SelectedMatchSpecHolder; 1]> as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}

pub(crate) enum MatchSpecDiagnosticPhaseOwnerFlight {
    Next,
    Scanning(SelectedMatchSpecDiagnosticNodeCursor),
    Source(dreamvm_term::OwnedTermNodeSource),
    SourceWord(ProcessWord),
    Printing,
    PrintedTerm(dreamvm_bif_erlang::MatchSpecDiagnosticBytes),
    MessageBytes(dreamvm_bif_erlang::MatchSpecDiagnosticBytes),
    Building {
        owned: Option<Vec<OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    List {
        owned: Option<Vec<OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    Final {
        owned: Option<Vec<OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    Installed,
}
pub(crate) enum MatchSpecDiagnosticPhaseOwnerForwardStorage {
    Next {},
    Scanning {},
    Source {},
    SourceWord {},
    Printing {},
    PrintedTerm {},
    MessageBytes {},
    Building {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    List {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    Final {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    Installed {},
}
pub(crate) enum MatchSpecDiagnosticPhaseOwnerInverseStorage {
    Next {},
    Scanning {},
    Source {},
    SourceWord {},
    Printing {},
    PrintedTerm {},
    MessageBytes {},
    Building {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    List {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    Final {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    Installed {},
}
impl crate::resident_owner_transfer::Custody for MatchSpecDiagnosticPhase {
    type Flight = MatchSpecDiagnosticPhaseOwnerFlight;
    type Forward = MatchSpecDiagnosticPhaseOwnerForwardStorage;
    type Inverse = MatchSpecDiagnosticPhaseOwnerInverseStorage;
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            MatchSpecDiagnosticPhase::Next => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::Next {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::Next {},
            )),
            MatchSpecDiagnosticPhase::Scanning(_) => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::Scanning {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::Scanning {},
            )),
            MatchSpecDiagnosticPhase::Source(_) => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::Source {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::Source {},
            )),
            MatchSpecDiagnosticPhase::SourceWord(_) => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::SourceWord {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::SourceWord {},
            )),
            MatchSpecDiagnosticPhase::Printing => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::Printing {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::Printing {},
            )),
            MatchSpecDiagnosticPhase::PrintedTerm(_) => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::PrintedTerm {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::PrintedTerm {},
            )),
            MatchSpecDiagnosticPhase::MessageBytes(_) => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::MessageBytes {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::MessageBytes {},
            )),
            MatchSpecDiagnosticPhase::Building { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    MatchSpecDiagnosticPhaseOwnerForwardStorage::Building { plan: plan_forward },
                    MatchSpecDiagnosticPhaseOwnerInverseStorage::Building { plan: plan_inverse },
                ))
            }
            MatchSpecDiagnosticPhase::List { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    MatchSpecDiagnosticPhaseOwnerForwardStorage::List { plan: plan_forward },
                    MatchSpecDiagnosticPhaseOwnerInverseStorage::List { plan: plan_inverse },
                ))
            }
            MatchSpecDiagnosticPhase::Final { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    MatchSpecDiagnosticPhaseOwnerForwardStorage::Final { plan: plan_forward },
                    MatchSpecDiagnosticPhaseOwnerInverseStorage::Final { plan: plan_inverse },
                ))
            }
            MatchSpecDiagnosticPhase::Installed => Ok((
                MatchSpecDiagnosticPhaseOwnerForwardStorage::Installed {},
                MatchSpecDiagnosticPhaseOwnerInverseStorage::Installed {},
            )),
        }
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            MatchSpecDiagnosticPhaseOwnerFlight::Next => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Next {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Scanning(_) => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Scanning {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Source(_) => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Source {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::SourceWord(_) => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::SourceWord {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Printing => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Printing {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::PrintedTerm(_) => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::PrintedTerm {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::MessageBytes(_) => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::MessageBytes {})
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Building { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Building { plan: plan_storage })
            }
            MatchSpecDiagnosticPhaseOwnerFlight::List { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::List { plan: plan_storage })
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Final { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Final { plan: plan_storage })
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Installed => {
                Ok(MatchSpecDiagnosticPhaseOwnerInverseStorage::Installed {})
            }
        }
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            MatchSpecDiagnosticPhaseOwnerFlight::Next => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::Scanning(_) => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::Source(_) => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::SourceWord(_) => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::Printing => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::PrintedTerm(_) => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::MessageBytes(_) => Ok(()),
            MatchSpecDiagnosticPhaseOwnerFlight::Building { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            MatchSpecDiagnosticPhaseOwnerFlight::List { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Final { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            MatchSpecDiagnosticPhaseOwnerFlight::Installed => Ok(()),
        }
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (MatchSpecDiagnosticPhase::Next, MatchSpecDiagnosticPhaseOwnerForwardStorage::Next {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Next
            }
            (MatchSpecDiagnosticPhase::Scanning(f0), MatchSpecDiagnosticPhaseOwnerForwardStorage::Scanning {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Scanning(f0)
            }
            (MatchSpecDiagnosticPhase::Source(f0), MatchSpecDiagnosticPhaseOwnerForwardStorage::Source {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Source(f0)
            }
            (MatchSpecDiagnosticPhase::SourceWord(f0), MatchSpecDiagnosticPhaseOwnerForwardStorage::SourceWord {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::SourceWord(f0)
            }
            (MatchSpecDiagnosticPhase::Printing, MatchSpecDiagnosticPhaseOwnerForwardStorage::Printing {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Printing
            }
            (MatchSpecDiagnosticPhase::PrintedTerm(f0), MatchSpecDiagnosticPhaseOwnerForwardStorage::PrintedTerm {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::PrintedTerm(f0)
            }
            (MatchSpecDiagnosticPhase::MessageBytes(f0), MatchSpecDiagnosticPhaseOwnerForwardStorage::MessageBytes {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::MessageBytes(f0)
            }
            (MatchSpecDiagnosticPhase::Building { owned, plan }, MatchSpecDiagnosticPhaseOwnerForwardStorage::Building { plan: plan_storage }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Building { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (MatchSpecDiagnosticPhase::List { owned, plan }, MatchSpecDiagnosticPhaseOwnerForwardStorage::List { plan: plan_storage }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::List { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (MatchSpecDiagnosticPhase::Final { owned, plan }, MatchSpecDiagnosticPhaseOwnerForwardStorage::Final { plan: plan_storage }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Final { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (MatchSpecDiagnosticPhase::Installed, MatchSpecDiagnosticPhaseOwnerForwardStorage::Installed {  }) => {
                MatchSpecDiagnosticPhaseOwnerFlight::Installed
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (MatchSpecDiagnosticPhaseOwnerFlight::Next, MatchSpecDiagnosticPhaseOwnerInverseStorage::Next {  }) => {
                MatchSpecDiagnosticPhase::Next
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::Scanning(f0), MatchSpecDiagnosticPhaseOwnerInverseStorage::Scanning {  }) => {
                MatchSpecDiagnosticPhase::Scanning(f0)
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::Source(f0), MatchSpecDiagnosticPhaseOwnerInverseStorage::Source {  }) => {
                MatchSpecDiagnosticPhase::Source(f0)
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::SourceWord(f0), MatchSpecDiagnosticPhaseOwnerInverseStorage::SourceWord {  }) => {
                MatchSpecDiagnosticPhase::SourceWord(f0)
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::Printing, MatchSpecDiagnosticPhaseOwnerInverseStorage::Printing {  }) => {
                MatchSpecDiagnosticPhase::Printing
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::PrintedTerm(f0), MatchSpecDiagnosticPhaseOwnerInverseStorage::PrintedTerm {  }) => {
                MatchSpecDiagnosticPhase::PrintedTerm(f0)
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::MessageBytes(f0), MatchSpecDiagnosticPhaseOwnerInverseStorage::MessageBytes {  }) => {
                MatchSpecDiagnosticPhase::MessageBytes(f0)
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::Building { owned, plan }, MatchSpecDiagnosticPhaseOwnerInverseStorage::Building { plan: plan_storage }) => {
                MatchSpecDiagnosticPhase::Building { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::List { owned, plan }, MatchSpecDiagnosticPhaseOwnerInverseStorage::List { plan: plan_storage }) => {
                MatchSpecDiagnosticPhase::List { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::Final { owned, plan }, MatchSpecDiagnosticPhaseOwnerInverseStorage::Final { plan: plan_storage }) => {
                MatchSpecDiagnosticPhase::Final { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (MatchSpecDiagnosticPhaseOwnerFlight::Installed, MatchSpecDiagnosticPhaseOwnerInverseStorage::Installed {  }) => {
                MatchSpecDiagnosticPhase::Installed
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

pub(crate) enum SelectedMatchSpecStageOwnerFlight {
    AwaitingDetach,
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    Evaluating {
        against: OwnedTerm,
        workspace: SelectedMatchSpecWorkspaceBox,
        semantic: crate::resident_owner_transfer::Flight<Option<SelectedMatchSpecSemanticBox>>,
        primitive: crate::resident_owner_transfer::Flight<Option<SelectedCallTracePrimitiveBox>>,
        source_cache: selected_call_trace::SourceCache,
        result: Option<OwnedTerm>,
    },
    Terminal {
        outcome: Option<SelectedTraceBodyOutcome>,
        report: SelectedMatchSpecLintReport,
        result: Option<OwnedTerm>,
        render: crate::resident_owner_transfer::Flight<MatchSpecDiagnosticRenderBox>,
    },
}
pub(crate) enum SelectedMatchSpecStageOwnerForwardStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    Evaluating {
        semantic: crate::resident_owner_transfer::Forward<Option<SelectedMatchSpecSemanticBox>>,
        primitive: crate::resident_owner_transfer::Forward<Option<SelectedCallTracePrimitiveBox>>,
    },
    Terminal {
        render: crate::resident_owner_transfer::Forward<MatchSpecDiagnosticRenderBox>,
    },
}
pub(crate) enum SelectedMatchSpecStageOwnerInverseStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    Evaluating {
        semantic: crate::resident_owner_transfer::Inverse<Option<SelectedMatchSpecSemanticBox>>,
        primitive: crate::resident_owner_transfer::Inverse<Option<SelectedCallTracePrimitiveBox>>,
    },
    Terminal {
        render: crate::resident_owner_transfer::Inverse<MatchSpecDiagnosticRenderBox>,
    },
}
impl crate::resident_owner_transfer::Custody for SelectedMatchSpecStage {
    type Flight = SelectedMatchSpecStageOwnerFlight;
    type Forward = SelectedMatchSpecStageOwnerForwardStorage;
    type Inverse = SelectedMatchSpecStageOwnerInverseStorage;
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            SelectedMatchSpecStage::AwaitingDetach => Ok((
                SelectedMatchSpecStageOwnerForwardStorage::AwaitingDetach {},
                SelectedMatchSpecStageOwnerInverseStorage::AwaitingDetach {},
            )),
            SelectedMatchSpecStage::Detaching(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    SelectedMatchSpecStageOwnerForwardStorage::Detaching { f0: f0_forward },
                    SelectedMatchSpecStageOwnerInverseStorage::Detaching { f0: f0_inverse },
                ))
            }
            SelectedMatchSpecStage::Evaluating {
                semantic,
                primitive,
                ..
            } => {
                let (semantic_forward, semantic_inverse) = <Option<
                    SelectedMatchSpecSemanticBox,
                > as crate::resident_owner_transfer::Custody>::prepare(
                    semantic, scope, lease
                )?;
                let (primitive_forward, primitive_inverse) = <Option<SelectedCallTracePrimitiveBox> as crate::resident_owner_transfer::Custody>::prepare(primitive, scope, lease)?;
                Ok((
                    SelectedMatchSpecStageOwnerForwardStorage::Evaluating {
                        semantic: semantic_forward,
                        primitive: primitive_forward,
                    },
                    SelectedMatchSpecStageOwnerInverseStorage::Evaluating {
                        semantic: semantic_inverse,
                        primitive: primitive_inverse,
                    },
                ))
            }
            SelectedMatchSpecStage::Terminal { render, .. } => {
                let (render_forward, render_inverse) = <MatchSpecDiagnosticRenderBox as crate::resident_owner_transfer::Custody>::prepare(render, scope, lease)?;
                Ok((
                    SelectedMatchSpecStageOwnerForwardStorage::Terminal {
                        render: render_forward,
                    },
                    SelectedMatchSpecStageOwnerInverseStorage::Terminal {
                        render: render_inverse,
                    },
                ))
            }
        }
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedMatchSpecStageOwnerFlight::AwaitingDetach => {
                Ok(SelectedMatchSpecStageOwnerInverseStorage::AwaitingDetach {})
            }
            SelectedMatchSpecStageOwnerFlight::Detaching(f0) => {
                let f0_storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(SelectedMatchSpecStageOwnerInverseStorage::Detaching { f0: f0_storage })
            }
            SelectedMatchSpecStageOwnerFlight::Evaluating {
                semantic,
                primitive,
                ..
            } => {
                let semantic_storage = <Option<SelectedMatchSpecSemanticBox> as crate::resident_owner_transfer::Custody>::prepare_restore(semantic, scope, lease)?;
                let primitive_storage = <Option<SelectedCallTracePrimitiveBox> as crate::resident_owner_transfer::Custody>::prepare_restore(primitive, scope, lease)?;
                Ok(SelectedMatchSpecStageOwnerInverseStorage::Evaluating {
                    semantic: semantic_storage,
                    primitive: primitive_storage,
                })
            }
            SelectedMatchSpecStageOwnerFlight::Terminal { render, .. } => {
                let render_storage = <MatchSpecDiagnosticRenderBox as crate::resident_owner_transfer::Custody>::prepare_restore(render, scope, lease)?;
                Ok(SelectedMatchSpecStageOwnerInverseStorage::Terminal {
                    render: render_storage,
                })
            }
        }
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedMatchSpecStageOwnerFlight::AwaitingDetach => Ok(()),
            SelectedMatchSpecStageOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            SelectedMatchSpecStageOwnerFlight::Evaluating {
                semantic,
                primitive,
                ..
            } => {
                <Option<SelectedMatchSpecSemanticBox> as crate::resident_owner_transfer::Custody>::validate_restore(semantic, scope, lease)?;
                <Option<SelectedCallTracePrimitiveBox> as crate::resident_owner_transfer::Custody>::validate_restore(primitive, scope, lease)?;
                Ok(())
            }
            SelectedMatchSpecStageOwnerFlight::Terminal { render, .. } => {
                <MatchSpecDiagnosticRenderBox as crate::resident_owner_transfer::Custody>::validate_restore(render, scope, lease)?;
                Ok(())
            }
        }
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (SelectedMatchSpecStage::AwaitingDetach, SelectedMatchSpecStageOwnerForwardStorage::AwaitingDetach {  }) => {
                SelectedMatchSpecStageOwnerFlight::AwaitingDetach
            }
            (SelectedMatchSpecStage::Detaching(f0), SelectedMatchSpecStageOwnerForwardStorage::Detaching { f0: f0_storage }) => {
                SelectedMatchSpecStageOwnerFlight::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (SelectedMatchSpecStage::Evaluating { against, workspace, semantic, primitive, source_cache, result }, SelectedMatchSpecStageOwnerForwardStorage::Evaluating { semantic: semantic_storage, primitive: primitive_storage }) => {
                SelectedMatchSpecStageOwnerFlight::Evaluating { against, workspace, semantic: <Option<SelectedMatchSpecSemanticBox> as crate::resident_owner_transfer::Custody>::withdraw(semantic, semantic_storage), primitive: <Option<SelectedCallTracePrimitiveBox> as crate::resident_owner_transfer::Custody>::withdraw(primitive, primitive_storage), source_cache, result }
            }
            (SelectedMatchSpecStage::Terminal { outcome, report, result, render }, SelectedMatchSpecStageOwnerForwardStorage::Terminal { render: render_storage }) => {
                SelectedMatchSpecStageOwnerFlight::Terminal { outcome, report, result, render: <MatchSpecDiagnosticRenderBox as crate::resident_owner_transfer::Custody>::withdraw(render, render_storage) }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (SelectedMatchSpecStageOwnerFlight::AwaitingDetach, SelectedMatchSpecStageOwnerInverseStorage::AwaitingDetach {  }) => {
                SelectedMatchSpecStage::AwaitingDetach
            }
            (SelectedMatchSpecStageOwnerFlight::Detaching(f0), SelectedMatchSpecStageOwnerInverseStorage::Detaching { f0: f0_storage }) => {
                SelectedMatchSpecStage::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (SelectedMatchSpecStageOwnerFlight::Evaluating { against, workspace, semantic, primitive, source_cache, result }, SelectedMatchSpecStageOwnerInverseStorage::Evaluating { semantic: semantic_storage, primitive: primitive_storage }) => {
                SelectedMatchSpecStage::Evaluating { against, workspace, semantic: <Option<SelectedMatchSpecSemanticBox> as crate::resident_owner_transfer::Custody>::restore(semantic, semantic_storage), primitive: <Option<SelectedCallTracePrimitiveBox> as crate::resident_owner_transfer::Custody>::restore(primitive, primitive_storage), source_cache, result }
            }
            (SelectedMatchSpecStageOwnerFlight::Terminal { outcome, report, result, render }, SelectedMatchSpecStageOwnerInverseStorage::Terminal { render: render_storage }) => {
                SelectedMatchSpecStage::Terminal { outcome, report, result, render: <MatchSpecDiagnosticRenderBox as crate::resident_owner_transfer::Custody>::restore(render, render_storage) }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

//! One-source match-specification test continuation.
//!
//! The lint index relinquishes its original source to the ordinary selected
//! compiler. Compilation then transfers that same source to the evaluator.
//! The upper process owner supplies exact semantic replies and owns the final
//! BEAM result; no term graph or resident word is reconstructed here.

use super::{
    SelectedMatchSpecLintDialect, SelectedMatchSpecLintIndexedDiagnostics,
    SelectedMatchSpecLintProgress, SelectedMatchSpecLintReport, SelectedMatchSpecLintWorkspace,
    SelectedTraceBodyOutcome, SelectedTraceMatchCompileCapacity, SelectedTraceMatchCompileFailure,
    SelectedTraceMatchCompileProgress, SelectedTraceMatchCompileRejection,
    SelectedTraceMatchCompileWorkspace, SelectedTraceMatchEvaluationCapacity,
    SelectedTraceMatchEvaluationFailure, SelectedTraceMatchEvaluationProgress,
    SelectedTraceMatchEvaluationRejection, SelectedTraceMatchEvaluationWorkspace,
    SelectedTraceSemanticReply, SelectedTraceSemanticRequest,
};
use dreamvm_bif_traits::TraceMatchSpecTarget;
use dreamvm_term::OwnedTerm;

/// One bounded work request or terminal from the original match-spec test.
pub enum SelectedMatchSpecTestProgress {
    /// Retained lint, compilation, or evaluation has more work.
    Pending {
        /// Units already consumed by this resume call.
        work_charged: usize,
    },
    /// The source-free lint or compiler workspace needs host scratch.
    NeedCompileCapacity {
        /// Units consumed before the capacity request.
        work_charged: usize,
        /// Exact host scratch required by the lint or compile stage.
        required: SelectedTraceMatchCompileCapacity,
    },
    /// Build the retained normalized source through the original term owner.
    NeedSourceBuild {
        /// Units consumed before requesting materialization.
        work_charged: usize,
    },
    /// The evaluator needs host scratch.
    NeedEvaluationCapacity {
        /// Units consumed before the capacity request.
        work_charged: usize,
        /// Exact host scratch required by the evaluator.
        required: SelectedTraceMatchEvaluationCapacity,
    },
    /// Settle one qualified semantic request against the original input.
    NeedSemantic {
        /// Units consumed before yielding the request.
        work_charged: usize,
        /// One source-qualified semantic operation awaiting its original input.
        request: SelectedTraceSemanticRequest,
    },
    /// Compilation failed. The report retains the original source for bounded
    /// `%T` rendering and the original ordered diagnostics.
    Error {
        /// Units consumed through the rejecting compile step.
        work_charged: usize,
        /// The exact compiler rejection. A syntax rejection returns OTP lint
        /// diagnostics; resource and source failures retain their own terminal.
        rejection: SelectedTraceMatchCompileRejection,
        /// Ordered diagnostics and their original retained source.
        report: SelectedMatchSpecLintReport,
    },
    /// Evaluation finished. The upper owner retains the materialized return
    /// term from its accepted semantic reply and this original-source report.
    Ready {
        /// Units consumed through the final evaluation step.
        work_charged: usize,
        /// One matched or unmatched body outcome and its trace flags.
        outcome: SelectedTraceBodyOutcome,
        /// Ordered diagnostics and their original retained source.
        report: SelectedMatchSpecLintReport,
    },
}

/// Resource or protocol failure from the exact current stage.
#[derive(Debug)]
pub enum SelectedMatchSpecTestFailure {
    /// Lint or compile rejected source or host resources.
    Compile(SelectedTraceMatchCompileFailure),
    /// The evaluator rejected a stale semantic reply or host resources.
    Evaluation(SelectedTraceMatchEvaluationFailure),
    /// The source could not be recovered after an invalid state transition.
    SourceOwnership,
    /// A completed continuation was resumed.
    Terminal,
}

enum Stage {
    Lint(SelectedMatchSpecLintWorkspace),
    Compile {
        workspace: SelectedTraceMatchCompileWorkspace,
        diagnostics: Option<SelectedMatchSpecLintIndexedDiagnostics>,
    },
    Evaluate {
        workspace: SelectedTraceMatchEvaluationWorkspace,
        diagnostics: Option<SelectedMatchSpecLintIndexedDiagnostics>,
    },
    Terminal,
}

/// Resumable canonical lint, compile, and one-input evaluation pipeline.
pub struct SelectedMatchSpecTestWorkspace {
    dialect: SelectedMatchSpecLintDialect,
    backtrace_depth: usize,
    stage: Stage,
}

impl SelectedMatchSpecTestWorkspace {
    /// Start with the one original specification source. The upper process
    /// owner retains the separate against argument until semantic settlement.
    #[must_use]
    pub fn new(
        source: OwnedTerm,
        dialect: SelectedMatchSpecLintDialect,
        backtrace_depth: usize,
    ) -> Self {
        Self {
            dialect,
            backtrace_depth,
            stage: Stage::Lint(SelectedMatchSpecLintWorkspace::new(source, dialect)),
        }
    }

    /// Borrow the exact evaluator for a pending semantic request.
    #[must_use]
    pub fn evaluator(&self) -> Option<&SelectedTraceMatchEvaluationWorkspace> {
        match &self.stage {
            Stage::Evaluate { workspace, .. } => Some(workspace),
            _ => None,
        }
    }

    /// Accept one generation-qualified semantic reply. The evaluator alone
    /// decides whether it satisfies its outstanding request.
    ///
    /// # Errors
    /// Rejects a reply outside the evaluation stage or a stale reply.
    pub fn accept_reply(
        &mut self,
        reply: SelectedTraceSemanticReply,
    ) -> Result<(), SelectedTraceMatchEvaluationRejection> {
        match &mut self.stage {
            Stage::Evaluate { workspace, .. } => workspace.accept_reply(reply),
            _ => Err(SelectedTraceMatchEvaluationRejection::Terminal),
        }
    }

    /// Grow only the scratch requested by the current lint or compile stage.
    ///
    /// # Errors
    /// Returns a typed refusal without replacing the retained source.
    pub fn reserve_compile_capacity(
        &mut self,
        required: SelectedTraceMatchCompileCapacity,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        match &mut self.stage {
            Stage::Lint(workspace) => workspace.reserve_capacity(required),
            Stage::Compile { workspace, .. } => workspace.reserve_capacity(required),
            _ => Err(SelectedTraceMatchCompileRejection::Terminal),
        }
    }

    /// Whether the current lint or compiler owns an execution-source build.
    #[doc(hidden)]
    pub fn source_build_pending(&self) -> bool {
        match &self.stage {
            Stage::Lint(workspace) => workspace.source_build_pending(),
            Stage::Compile { workspace, .. } => workspace.source_build_pending(),
            _ => false,
        }
    }

    /// Withdraw the prepared execution-source build from its current stage.
    #[doc(hidden)]
    pub fn take_source_build(&mut self) -> Option<dreamvm_term::PreparedTermBuildPlan> {
        match &mut self.stage {
            Stage::Lint(workspace) => workspace.take_source_build(),
            Stage::Compile { workspace, .. } => workspace.take_source_build(),
            _ => None,
        }
    }

    /// Restore the exact refused execution-source build.
    ///
    /// # Errors
    /// Rejects restoration outside the lint or compile stage.
    #[doc(hidden)]
    pub fn restore_source_build(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        match &mut self.stage {
            Stage::Lint(workspace) => workspace.restore_source_build(plan),
            Stage::Compile { workspace, .. } => workspace.restore_source_build(plan),
            _ => Err(SelectedTraceMatchCompileRejection::Terminal),
        }
    }

    /// Accept materialization under the original process request authority.
    ///
    /// # Errors
    /// Rejects completion outside the pending lint or compile build.
    #[doc(hidden)]
    pub fn finish_source_build(
        &mut self,
        source: OwnedTerm,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        match &mut self.stage {
            Stage::Lint(workspace) => workspace.finish_source_build(source),
            Stage::Compile { workspace, .. } => workspace.finish_source_build(source),
            _ => Err(SelectedTraceMatchCompileRejection::Terminal),
        }
    }

    /// Grow only evaluator scratch requested by the current evaluation stage.
    ///
    /// # Errors
    /// Returns a typed refusal without changing the semantic request.
    pub fn reserve_evaluation_capacity(
        &mut self,
        required: SelectedTraceMatchEvaluationCapacity,
    ) -> Result<(), SelectedTraceMatchEvaluationRejection> {
        match &mut self.stage {
            Stage::Evaluate { workspace, .. } => workspace.reserve_capacity(required),
            _ => Err(SelectedTraceMatchEvaluationRejection::Terminal),
        }
    }

    /// Advance the original source through lint, compilation, and one result.
    /// Each phase transition consumes one unit of this call's work budget.
    ///
    /// # Errors
    /// Reports source, resource, or semantic failure from the exact stage.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<SelectedMatchSpecTestProgress, SelectedMatchSpecTestFailure> {
        if work_budget == 0 {
            return Err(SelectedMatchSpecTestFailure::Compile(
                SelectedTraceMatchCompileFailure {
                    rejection: SelectedTraceMatchCompileRejection::EmptyWorkBudget,
                    work_charged: 0,
                },
            ));
        }
        let mut charged = 0;
        while charged < work_budget {
            match &mut self.stage {
                Stage::Lint(workspace) => match workspace.resume(work_budget - charged) {
                    Ok(SelectedMatchSpecLintProgress::Pending { work_charged }) => {
                        return Ok(SelectedMatchSpecTestProgress::Pending {
                            work_charged: charged + work_charged,
                        });
                    }
                    Ok(SelectedMatchSpecLintProgress::NeedSourceBuild { work_charged }) => {
                        return Ok(SelectedMatchSpecTestProgress::NeedSourceBuild {
                            work_charged: charged + work_charged,
                        });
                    }
                    Ok(SelectedMatchSpecLintProgress::Rejected { mut failure }) => {
                        failure.work_charged += charged;
                        return Err(SelectedMatchSpecTestFailure::Compile(failure));
                    }
                    Ok(SelectedMatchSpecLintProgress::NeedCapacity {
                        work_charged,
                        required,
                    }) => {
                        return Ok(SelectedMatchSpecTestProgress::NeedCompileCapacity {
                            work_charged: charged + work_charged,
                            required,
                        });
                    }
                    Ok(SelectedMatchSpecLintProgress::Ready {
                        work_charged,
                        mut report,
                    }) => {
                        if report.precheck_failed {
                            self.stage = Stage::Terminal;
                            return Ok(SelectedMatchSpecTestProgress::Error {
                                work_charged: charged + work_charged,
                                rejection: SelectedTraceMatchCompileRejection::Invalid(
                                    "match specification precheck",
                                ),
                                report,
                            });
                        }
                        let original = report.take_original_source();
                        let (source, diagnostics) = report.into_compiler_source();
                        let mut workspace = match self.dialect {
                            SelectedMatchSpecLintDialect::Trace => {
                                SelectedTraceMatchCompileWorkspace::with_backtrace_depth(
                                    source,
                                    TraceMatchSpecTarget::Call,
                                    self.backtrace_depth,
                                )
                            }
                            SelectedMatchSpecLintDialect::Table => {
                                SelectedTraceMatchCompileWorkspace::new_ets_match_spec(source)
                            }
                        };
                        workspace.retain_original_source(original);
                        self.stage = Stage::Compile {
                            workspace,
                            diagnostics: Some(diagnostics),
                        };
                        charged += work_charged.max(1);
                    }
                    Err(rejection) => {
                        return Err(SelectedMatchSpecTestFailure::Compile(
                            SelectedTraceMatchCompileFailure {
                                rejection,
                                work_charged: charged,
                            },
                        ));
                    }
                },
                Stage::Compile {
                    workspace,
                    diagnostics,
                } => match workspace.resume(work_budget - charged) {
                    Ok(SelectedTraceMatchCompileProgress::Pending { work_charged }) => {
                        return Ok(SelectedMatchSpecTestProgress::Pending {
                            work_charged: charged + work_charged,
                        });
                    }
                    Ok(SelectedTraceMatchCompileProgress::NeedSourceBuild { work_charged }) => {
                        return Ok(SelectedMatchSpecTestProgress::NeedSourceBuild {
                            work_charged: charged + work_charged,
                        });
                    }
                    Ok(SelectedTraceMatchCompileProgress::NeedCapacity {
                        work_charged,
                        required,
                    }) => {
                        return Ok(SelectedMatchSpecTestProgress::NeedCompileCapacity {
                            work_charged: charged + work_charged,
                            required,
                        });
                    }
                    Ok(SelectedTraceMatchCompileProgress::Ready {
                        work_charged,
                        program,
                    }) => {
                        let workspace = match self.dialect {
                            SelectedMatchSpecLintDialect::Trace => {
                                SelectedTraceMatchEvaluationWorkspace::new(program)
                            }
                            SelectedMatchSpecLintDialect::Table => {
                                SelectedTraceMatchEvaluationWorkspace::new_ets_select(program)
                            }
                        };
                        self.stage = Stage::Evaluate {
                            workspace,
                            diagnostics: diagnostics.take(),
                        };
                        charged += work_charged.max(1);
                    }
                    Err(failure) => {
                        let old = std::mem::replace(&mut self.stage, Stage::Terminal);
                        let Stage::Compile {
                            workspace,
                            diagnostics,
                        } = old
                        else {
                            return Err(SelectedMatchSpecTestFailure::SourceOwnership);
                        };
                        let source = workspace
                            .recover_failed_source()
                            .ok_or(SelectedMatchSpecTestFailure::SourceOwnership)?;
                        let diagnostics =
                            diagnostics.ok_or(SelectedMatchSpecTestFailure::SourceOwnership)?;
                        return Ok(SelectedMatchSpecTestProgress::Error {
                            work_charged: charged + failure.work_charged,
                            rejection: failure.rejection,
                            report: diagnostics.with_source(source),
                        });
                    }
                },
                Stage::Evaluate {
                    workspace,
                    diagnostics,
                } => match workspace.resume(work_budget - charged) {
                    Ok(SelectedTraceMatchEvaluationProgress::Pending { work_charged }) => {
                        return Ok(SelectedMatchSpecTestProgress::Pending {
                            work_charged: charged + work_charged,
                        });
                    }
                    Ok(SelectedTraceMatchEvaluationProgress::NeedCapacity {
                        work_charged,
                        required,
                    }) => {
                        return Ok(SelectedMatchSpecTestProgress::NeedEvaluationCapacity {
                            work_charged: charged + work_charged,
                            required,
                        });
                    }
                    Ok(SelectedTraceMatchEvaluationProgress::NeedSemantic {
                        work_charged,
                        request,
                    }) => {
                        return Ok(SelectedMatchSpecTestProgress::NeedSemantic {
                            work_charged: charged + work_charged,
                            request,
                        });
                    }
                    Ok(SelectedTraceMatchEvaluationProgress::Ready {
                        work_charged,
                        outcome,
                    }) => {
                        let source = workspace.source_for_diagnostic();
                        let report = diagnostics
                            .take()
                            .ok_or(SelectedMatchSpecTestFailure::SourceOwnership)?
                            .with_source(source);
                        self.stage = Stage::Terminal;
                        return Ok(SelectedMatchSpecTestProgress::Ready {
                            work_charged: charged + work_charged,
                            outcome,
                            report,
                        });
                    }
                    Err(failure) => {
                        self.stage = Stage::Terminal;
                        return Err(SelectedMatchSpecTestFailure::Evaluation(failure));
                    }
                },
                Stage::Terminal => return Err(SelectedMatchSpecTestFailure::Terminal),
            }
        }
        Ok(SelectedMatchSpecTestProgress::Pending {
            work_charged: charged,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_table_spec_stops_before_compilation() {
        let mut workspace = SelectedMatchSpecTestWorkspace::new(
            OwnedTerm::portable_nil(),
            SelectedMatchSpecLintDialect::Table,
            0,
        );
        loop {
            match workspace.resume(1).unwrap() {
                SelectedMatchSpecTestProgress::Pending { .. } => {}
                SelectedMatchSpecTestProgress::NeedCompileCapacity { required, .. } => {
                    workspace.reserve_compile_capacity(required).unwrap();
                }
                SelectedMatchSpecTestProgress::Error { report, .. } => {
                    assert!(report.precheck_failed);
                    assert_eq!(
                        report.diagnostics[0].template,
                        "Match programs are not in a list."
                    );
                    break;
                }
                _ => panic!("empty match program must stop at outer precheck"),
            }
        }
    }
}

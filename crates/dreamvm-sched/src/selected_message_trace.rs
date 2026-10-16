//! Original TRACE evaluator progress for an accepted message event.
//!
//! Send and visible-receive transactions retain their frozen routes and this
//! rootless progress. Canonical primitive words remain in their independent
//! process banks; this module never owns an interpreter or publishes an event.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ets::{
    SelectedTraceBodyOutcome, SelectedTraceMatchEvaluationProgress as EvaluationProgress,
    SelectedTraceMatchEvaluationRejection as EvaluationRejection,
    SelectedTraceMatchEvaluationWorkspace, SelectedTraceMatchProgram, SelectedTraceSemanticRequest,
};
use dreamvm_interp::selected_trace_expression::{
    ExpressionBuild, ExpressionContext, ExpressionPrimitive, Failure, Progress, SourceCache,
    SourceRequest,
};
use dreamvm_term::{OwnedTerm, Pid, SchedulerTermLease};

pub(crate) struct PendingMessageTraceEvaluation {
    workspace: SelectedTraceMatchEvaluationWorkspace,
    arguments: OwnedTerm,
    source: Option<SourceRequest>,
    cache: SourceCache,
    result: Option<OwnedTerm>,
}

pub(crate) enum MessageTraceEvaluationStep {
    Pending {
        work_charged: usize,
        allocation_retry: bool,
    },
    Primitive {
        argument_count: usize,
    },
    Rejected {
        failure: Failure,
        work_charged: usize,
    },
    Rootless {
        request: SelectedTraceSemanticRequest,
        work_charged: usize,
    },
    Ready {
        outcome: SelectedTraceBodyOutcome,
        result: Option<OwnedTerm>,
        work_charged: usize,
    },
}

impl PendingMessageTraceEvaluation {
    pub(crate) fn new(program: Arc<SelectedTraceMatchProgram>, arguments: OwnedTerm) -> Self {
        Self {
            workspace: SelectedTraceMatchEvaluationWorkspace::new(program),
            arguments,
            source: None,
            cache: SourceCache::default(),
            result: None,
        }
    }

    pub(crate) fn take_primitive(&mut self) -> Result<ExpressionPrimitive, Failure> {
        self.source
            .as_mut()
            .and_then(SourceRequest::take_expression_primitive)
            .ok_or(Failure::Semantic)
    }

    pub(crate) fn finish_primitive(
        &mut self,
        result: Result<OwnedTerm, ()>,
    ) -> Result<(), Failure> {
        self.source
            .as_mut()
            .ok_or(Failure::Semantic)?
            .finish_expression_primitive(result)
    }

    pub(crate) fn accept_rootless_reply(
        &mut self,
        reply: dreamvm_ets::SelectedTraceSemanticReply,
    ) -> Result<(), Failure> {
        self.workspace
            .accept_reply(reply)
            .map_err(|_| Failure::Semantic)?;
        self.source = None;
        Ok(())
    }

    /// Advance only the existing evaluator and source projection owners.
    /// A primitive is not removed until its caller admits the original bank.
    pub(crate) fn advance(
        &mut self,
        lease: &SchedulerTermLease,
        atoms: &AtomTable,
        tracee: &Pid,
        dump: &[u8],
        budget: usize,
    ) -> Result<MessageTraceEvaluationStep, Failure> {
        if budget == 0 {
            return Err(Failure::Semantic);
        }
        if let Some(source) = self.source.as_mut() {
            if let Some(build) = source.take_expression_build() {
                let ExpressionBuild { sources, plan } = build;
                return match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    lease,
                    sources,
                    plan,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                ) {
                    Ok((result, false)) => {
                        source.finish_expression_build(result)?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: false,
                        })
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        source.restore_expression_build(ExpressionBuild {
                            sources: owned,
                            plan,
                        })?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: true,
                        })
                    }
                    Ok((_, true))
                    | Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                        Err(Failure::Semantic)
                    }
                };
            }
            if let Some(retry) = source.finish_expression_projection(lease)? {
                return Ok(MessageTraceEvaluationStep::Pending {
                    work_charged: usize::from(!retry),
                    allocation_retry: retry,
                });
            }
            if let Some(argument_count) = source.expression_primitive_argument_count() {
                return Ok(MessageTraceEvaluationStep::Primitive { argument_count });
            }
            if source.literal_plan_pending() {
                let plan = source.take_literal_plan()?.ok_or(Failure::Semantic)?;
                return match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    lease,
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                ) {
                    Ok((result, false)) => {
                        source.finish_literal_source(result)?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: false,
                        })
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        assert!(
                            owned.is_empty(),
                            "the original literal plan has no input roles"
                        );
                        source.restore_literal_plan(plan)?;
                        Ok(MessageTraceEvaluationStep::Pending {
                            work_charged: 1,
                            allocation_retry: true,
                        })
                    }
                    Ok((_, true))
                    | Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                        Err(Failure::Semantic)
                    }
                };
            }
            if source.map_finish_pending() {
                let retry = source.finish_map_lookup(lease)?;
                return Ok(MessageTraceEvaluationStep::Pending {
                    work_charged: usize::from(!retry),
                    allocation_retry: retry,
                });
            }
            match source.resume(
                &self.workspace,
                &mut self.cache,
                ExpressionContext::for_message(tracee, dump),
                budget,
            )? {
                Progress::Rejected {
                    failure,
                    work_charged,
                } => {
                    return Ok(MessageTraceEvaluationStep::Rejected {
                        failure,
                        work_charged,
                    });
                }
                Progress::Pending {
                    work_charged,
                    allocation_retry,
                } => {
                    return Ok(MessageTraceEvaluationStep::Pending {
                        work_charged,
                        allocation_retry,
                    });
                }
                Progress::Rootless {
                    work_charged,
                    request,
                } => {
                    return Ok(MessageTraceEvaluationStep::Rootless {
                        request,
                        work_charged,
                    });
                }
                Progress::Ready {
                    work_charged,
                    reply,
                } => {
                    if let Some(result) = source.take_body_result() {
                        self.result = Some(result);
                    }
                    self.workspace
                        .accept_reply(reply)
                        .map_err(|_| Failure::Semantic)?;
                    self.source = None;
                    return Ok(MessageTraceEvaluationStep::Pending {
                        work_charged,
                        allocation_retry: false,
                    });
                }
            }
        }
        let progress = match self.workspace.resume(budget) {
            Ok(progress) => progress,
            Err(failure) => {
                return Ok(MessageTraceEvaluationStep::Rejected {
                    failure: match failure.rejection {
                        EvaluationRejection::Storage => Failure::Storage,
                        EvaluationRejection::SystemLimit => Failure::Resource,
                        _ => Failure::Semantic,
                    },
                    work_charged: failure.work_charged,
                });
            }
        };
        match progress {
            EvaluationProgress::Pending { work_charged } => {
                Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: false,
                })
            }
            EvaluationProgress::NeedCapacity {
                work_charged,
                required,
            } => match self.workspace.reserve_capacity(required) {
                Ok(()) => Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: false,
                }),
                Err(EvaluationRejection::Storage) => Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: true,
                }),
                Err(_) => Err(Failure::Semantic),
            },
            EvaluationProgress::NeedSemantic {
                work_charged,
                request,
            } => {
                self.source = Some(SourceRequest::new(request, self.arguments.clone())?);
                Ok(MessageTraceEvaluationStep::Pending {
                    work_charged,
                    allocation_retry: false,
                })
            }
            EvaluationProgress::Ready {
                work_charged,
                outcome,
            } => Ok(MessageTraceEvaluationStep::Ready {
                outcome,
                result: self.result.take(),
                work_charged,
            }),
        }
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

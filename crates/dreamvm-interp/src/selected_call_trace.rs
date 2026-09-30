//! Host settlement of source paths requested by the ETS evaluator.

use std::collections::VecDeque;

use dreamvm_ets::{
    SelectedTraceInputPathId, SelectedTraceInputPathStep, SelectedTraceInputRole,
    SelectedTraceMatchEvaluationWorkspace, SelectedTraceSemanticOperation,
    SelectedTraceSemanticReply, SelectedTraceSemanticRequest, SelectedTraceValueShape,
};
use dreamvm_term::{
    OwnedTerm, OwnedTermContainerShape, OwnedTermContainerShapeProgress,
    OwnedTermExactCompareProgress, OwnedTermExactCompareWorkspace,
};

struct SourcePath {
    current: SelectedTraceInputPathId,
    steps: VecDeque<usize>,
    complete: bool,
    matched: bool,
}

impl SourcePath {
    fn new(current: SelectedTraceInputPathId) -> Self {
        Self {
            current,
            steps: VecDeque::new(),
            complete: false,
            matched: false,
        }
    }

    fn step(&mut self, workspace: &SelectedTraceMatchEvaluationWorkspace) -> Result<(), Failure> {
        if let Some((parent, step)) = workspace.input_path_parent_step(self.current) {
            let SelectedTraceInputPathStep::Child(index) = step else {
                return Err(Failure::Semantic);
            };
            self.steps.try_reserve(1).map_err(|_| Failure::Storage)?;
            self.steps.push_front(index as usize);
            self.current = parent;
        } else {
            let role = workspace
                .input_path_root(self.current)
                .ok_or(Failure::Semantic)?;
            self.matched = role == SelectedTraceInputRole::MatchedObject;
            self.complete = true;
        }
        Ok(())
    }
}

pub(super) enum Failure {
    Storage,
    Semantic,
}

pub(super) enum Progress {
    Pending {
        work_charged: usize,
        allocation_retry: bool,
    },
    Rootless {
        work_charged: usize,
        request: SelectedTraceSemanticRequest,
    },
    Ready {
        work_charged: usize,
        reply: SelectedTraceSemanticReply,
    },
}

/// The match evaluator owns the request and all pattern decisions. This host
/// continuation resolves only its exact source paths and existing term pair.
pub(super) struct SourceRequest {
    request: Option<SelectedTraceSemanticRequest>,
    source: Option<OwnedTerm>,
    left: SourcePath,
    right: SourcePath,
    pair: Option<OwnedTermExactCompareWorkspace>,
}

impl SourceRequest {
    pub(super) fn new(
        request: SelectedTraceSemanticRequest,
        source: OwnedTerm,
    ) -> Result<Self, Failure> {
        let (left, right, describe) = match request.operation() {
            SelectedTraceSemanticOperation::ExactInputs { left, right } => (left, right, false),
            SelectedTraceSemanticOperation::Describe { input } => (input, input, true),
            _ => return Err(Failure::Semantic),
        };
        Ok(Self {
            request: Some(request),
            source: Some(source),
            left: SourcePath::new(left),
            right: {
                let mut path = SourcePath::new(right);
                if describe {
                    path.complete = true;
                    path.matched = true;
                }
                path
            },
            pair: None,
        })
    }

    pub(super) fn resume(
        &mut self,
        workspace: &SelectedTraceMatchEvaluationWorkspace,
        budget: usize,
    ) -> Result<Progress, Failure> {
        if budget == 0 {
            return Err(Failure::Semantic);
        }
        let mut charged = 0;
        while charged < budget && self.pair.is_none() {
            let step = if !self.left.complete {
                self.left.step(workspace)
            } else if !self.right.complete {
                self.right.step(workspace)
            } else {
                if !self.left.matched || !self.right.matched {
                    return Ok(Progress::Rootless {
                        work_charged: charged,
                        request: self.request.take().ok_or(Failure::Semantic)?,
                    });
                }
                let source = self.source.take().ok_or(Failure::Semantic)?;
                self.pair = Some(
                    if matches!(
                        self.request.as_ref().ok_or(Failure::Semantic)?.operation(),
                        SelectedTraceSemanticOperation::Describe { .. }
                    ) {
                        OwnedTermExactCompareWorkspace::for_container_shape(
                            source,
                            std::mem::take(&mut self.left.steps),
                        )
                    } else {
                        OwnedTermExactCompareWorkspace::new(
                            source.clone(),
                            source,
                            std::mem::take(&mut self.left.steps),
                            std::mem::take(&mut self.right.steps),
                        )
                    },
                );
                Ok(())
            };
            match step {
                Ok(()) => charged += 1,
                Err(Failure::Storage) => {
                    return Ok(Progress::Pending {
                        work_charged: charged,
                        allocation_retry: true,
                    });
                }
                Err(failure) => return Err(failure),
            }
        }
        if charged == budget {
            return Ok(Progress::Pending {
                work_charged: charged,
                allocation_retry: false,
            });
        }
        if matches!(
            self.request.as_ref().ok_or(Failure::Semantic)?.operation(),
            SelectedTraceSemanticOperation::Describe { .. }
        ) {
            return match self
                .pair
                .as_mut()
                .ok_or(Failure::Semantic)?
                .resume_container_shape(budget - charged)
            {
                Ok(OwnedTermContainerShapeProgress::Pending { work_charged }) => {
                    Ok(Progress::Pending {
                        work_charged: charged + work_charged,
                        allocation_retry: false,
                    })
                }
                Ok(OwnedTermContainerShapeProgress::Ready {
                    work_charged,
                    shape,
                }) => {
                    let shape = match shape {
                        OwnedTermContainerShape::Tuple { arity } => {
                            SelectedTraceValueShape::Tuple { arity }
                        }
                        OwnedTermContainerShape::Cons => SelectedTraceValueShape::Cons,
                        OwnedTermContainerShape::Map { pair_count } => {
                            SelectedTraceValueShape::Map { pair_count }
                        }
                        OwnedTermContainerShape::Other => SelectedTraceValueShape::NonContainer,
                    };
                    Ok(Progress::Ready {
                        work_charged: charged + work_charged,
                        reply: self
                            .request
                            .take()
                            .ok_or(Failure::Semantic)?
                            .reply_shape(shape),
                    })
                }
                Err(failure) if failure.is_storage_refusal() => Ok(Progress::Pending {
                    work_charged: charged + failure.work_charged,
                    allocation_retry: true,
                }),
                Err(_) => Err(Failure::Semantic),
            };
        }
        match self
            .pair
            .as_mut()
            .ok_or(Failure::Semantic)?
            .resume(budget - charged)
        {
            Ok(OwnedTermExactCompareProgress::Pending { work_charged }) => Ok(Progress::Pending {
                work_charged: charged + work_charged,
                allocation_retry: false,
            }),
            Ok(OwnedTermExactCompareProgress::Ready {
                work_charged,
                ordering,
            }) => {
                let request = self.request.take().ok_or(Failure::Semantic)?;
                Ok(Progress::Ready {
                    work_charged: charged + work_charged,
                    reply: request.reply_boolean(ordering.is_eq()),
                })
            }
            Err(failure) => {
                if failure.is_storage_refusal() {
                    Ok(Progress::Pending {
                        work_charged: charged + failure.work_charged,
                        allocation_retry: true,
                    })
                } else {
                    Err(Failure::Semantic)
                }
            }
        }
    }
}

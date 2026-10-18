//! Host settlement of source paths requested by the ETS evaluator.

use std::collections::VecDeque;

use dreamvm_ets::selected_literal_build as literal;

#[path = "selected_call_trace_expression.rs"]
mod expression;
pub use expression::{
    Context as ExpressionContext, OwnedBuild as ExpressionBuild,
    OwnedBuildTransfer as ExpressionBuildTransfer, Primitive as ExpressionPrimitive,
};

use dreamvm_ets::{
    SelectedTraceInputPathId, SelectedTraceInputPathStep, SelectedTraceInputRole,
    SelectedTraceMatchEvaluationWorkspace, SelectedTraceProgramNode,
    SelectedTraceSemanticOperation, SelectedTraceSemanticReply, SelectedTraceSemanticRequest,
    SelectedTraceValueShape,
};
use dreamvm_term::{
    OwnedTerm, OwnedTermContainerShape, OwnedTermContainerShapeProgress,
    OwnedTermExactCompareProgress, OwnedTermExactCompareWorkspace, PreparedTermBuildPlan,
};

struct SourcePath {
    current: SelectedTraceInputPathId,
    steps: VecDeque<usize>,
    resolved: Option<OwnedTerm>,
    cache_search: Option<usize>,
    complete: bool,
    matched: bool,
}

impl SourcePath {
    fn new(current: SelectedTraceInputPathId) -> Self {
        Self {
            current,
            steps: VecDeque::new(),
            resolved: None,
            cache_search: None,
            complete: false,
            matched: false,
        }
    }

    fn step(
        &mut self,
        workspace: &SelectedTraceMatchEvaluationWorkspace,
        cache: &SourceCache,
    ) -> Result<(), Failure> {
        if let Some((parent, step)) = workspace.input_path_parent_step(self.current) {
            let index = match step {
                SelectedTraceInputPathStep::Child(index) => index,
                SelectedTraceInputPathStep::MapValue(key) => {
                    let remaining = self.cache_search.get_or_insert(cache.entries.len());
                    *remaining = remaining.checked_sub(1).ok_or(Failure::Semantic)?;
                    let entry = &cache.entries[*remaining];
                    if entry.map == parent && entry.key == key {
                        self.resolved = Some(entry.value.clone());
                        self.complete = true;
                        self.matched = true;
                    }
                    return Ok(());
                }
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

struct CacheEntry {
    map: SelectedTraceInputPathId,
    key: SelectedTraceProgramNode,
    value: OwnedTerm,
}

#[derive(Default)]
#[doc(hidden)]
pub struct SourceCache {
    entries: Vec<CacheEntry>,
}

#[doc(hidden)]
pub enum Failure {
    Storage,
    Semantic,
    Resource,
}

#[doc(hidden)]
pub enum Progress {
    Rejected {
        failure: Failure,
        work_charged: usize,
    },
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

// Preserve the prepared literal transaction inline through retry and terminal
// transfer, without introducing a boxing allocation at a phase boundary.
#[allow(clippy::large_enum_variant)]
enum LiteralSource {
    Building(Option<literal::LiteralBuild>),
    Prepared(Option<PreparedTermBuildPlan>),
    Ready(OwnedTerm),
}

#[allow(clippy::large_enum_variant)]
enum LiteralSourceTransfer {
    Building(Option<literal::LiteralBuildTransfer>),
    Prepared(Option<dreamvm_term::PreparedTermBuildPlanTransfer>),
    Ready(OwnedTerm),
}

impl LiteralSource {
    fn into_transfer(self) -> LiteralSourceTransfer {
        match self {
            Self::Building(build) => {
                LiteralSourceTransfer::Building(build.map(literal::LiteralBuild::into_transfer))
            }
            Self::Prepared(plan) => LiteralSourceTransfer::Prepared(
                plan.map(dreamvm_term::PreparedTermBuildPlan::into_transfer),
            ),
            Self::Ready(source) => LiteralSourceTransfer::Ready(source),
        }
    }
}

impl LiteralSourceTransfer {
    fn restore(self) -> LiteralSource {
        match self {
            Self::Building(build) => {
                LiteralSource::Building(build.map(literal::LiteralBuildTransfer::restore))
            }
            Self::Prepared(plan) => LiteralSource::Prepared(
                plan.map(dreamvm_term::PreparedTermBuildPlanTransfer::restore),
            ),
            Self::Ready(source) => LiteralSource::Ready(source),
        }
    }
}

/// The match evaluator owns the request and all pattern decisions. This host
/// continuation resolves only its exact source paths and existing term pair.
#[doc(hidden)]
pub struct SourceRequest {
    request: Option<SelectedTraceSemanticRequest>,
    source: Option<OwnedTerm>,
    left: Option<SourcePath>,
    right: Option<SourcePath>,
    expression: Option<expression::Expression>,
    body_result: Option<OwnedTerm>,
    pair: Option<OwnedTermExactCompareWorkspace>,
    literal_node: Option<SelectedTraceProgramNode>,
    literal_source: Option<LiteralSource>,
    lookup_done: bool,
    lookup_value: Option<Option<OwnedTerm>>,
}

/// Inert exact custody of evaluator source paths and completed host work.
#[doc(hidden)]
pub struct SourceRequestTransfer {
    request: Option<SelectedTraceSemanticRequest>,
    source: Option<OwnedTerm>,
    left: Option<SourcePath>,
    right: Option<SourcePath>,
    expression: Option<expression::ExpressionTransfer>,
    body_result: Option<OwnedTerm>,
    pair: Option<OwnedTermExactCompareWorkspace>,
    literal_node: Option<SelectedTraceProgramNode>,
    literal_source: Option<LiteralSourceTransfer>,
    lookup_done: bool,
    lookup_value: Option<Option<OwnedTerm>>,
}

impl SourceRequest {
    pub fn into_transfer(self) -> SourceRequestTransfer {
        let Self {
            request,
            source,
            left,
            right,
            expression,
            body_result,
            pair,
            literal_node,
            literal_source,
            lookup_done,
            lookup_value,
        } = self;
        let expression = expression.map(expression::Expression::into_transfer);
        let literal_source = literal_source.map(LiteralSource::into_transfer);
        SourceRequestTransfer {
            request,
            source,
            left,
            right,
            expression,
            body_result,
            pair,
            literal_node,
            literal_source,
            lookup_done,
            lookup_value,
        }
    }
}

impl SourceRequestTransfer {
    pub fn restore(self) -> SourceRequest {
        let Self {
            request,
            source,
            left,
            right,
            expression,
            body_result,
            pair,
            literal_node,
            literal_source,
            lookup_done,
            lookup_value,
        } = self;
        let expression = expression.map(expression::ExpressionTransfer::restore);
        let literal_source = literal_source.map(LiteralSourceTransfer::restore);
        SourceRequest {
            request,
            source,
            left,
            right,
            expression,
            body_result,
            pair,
            literal_node,
            literal_source,
            lookup_done,
            lookup_value,
        }
    }
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<SourceRequestTransfer>();
};

impl SourceRequest {
    /// Retain the original source for one supported semantic request.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] for an unsupported semantic operation.
    pub fn new(request: SelectedTraceSemanticRequest, source: OwnedTerm) -> Result<Self, Failure> {
        let expression = match request.operation() {
            SelectedTraceSemanticOperation::EvaluateGuard { recipe } => {
                Some(expression::Expression::new(recipe, false))
            }
            SelectedTraceSemanticOperation::EvaluateBody { recipe } => {
                Some(expression::Expression::new(recipe, true))
            }
            _ => None,
        };
        if let Some(expression) = expression {
            return Ok(Self {
                request: Some(request),
                source: Some(source),
                left: None,
                right: None,
                expression: Some(expression),
                body_result: None,
                pair: None,
                literal_node: None,
                literal_source: None,
                lookup_done: false,
                lookup_value: None,
            });
        }
        let (left, right, describe, literal_node) = match request.operation() {
            SelectedTraceSemanticOperation::ExactInputs { left, right } => {
                (left, right, false, None)
            }
            SelectedTraceSemanticOperation::Describe { input } => (input, input, true, None),
            SelectedTraceSemanticOperation::ExactInputLiteral { input, literal } => {
                (input, input, false, Some(literal))
            }
            SelectedTraceSemanticOperation::MapLookup { map, key } => (map, map, false, Some(key)),
            _ => return Err(Failure::Semantic),
        };
        Ok(Self {
            request: Some(request),
            source: Some(source),
            left: Some(SourcePath::new(left)),
            expression: None,
            body_result: None,
            right: {
                let mut path = SourcePath::new(right);
                if describe || literal_node.is_some() {
                    path.complete = true;
                    path.matched = true;
                }
                Some(path)
            },
            pair: None,
            literal_node,
            lookup_done: false,
            lookup_value: None,
            literal_source: literal_node.map(|_| LiteralSource::Building(None)),
        })
    }

    pub fn expression_service_pending(&self) -> bool {
        self.expression.as_ref().is_some_and(|expression| {
            expression.build_pending()
                || expression.projection_pending()
                || expression.primitive_pending()
        })
    }
    pub fn take_body_result(&mut self) -> Option<OwnedTerm> {
        self.body_result.take()
    }
    pub fn take_expression_build(&mut self) -> Option<ExpressionBuild> {
        self.expression.as_mut()?.take_build()
    }
    /// Restore a refused expression build to its original pending seat.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] when no expression build was taken or
    /// another build already occupies that seat.
    pub fn restore_expression_build(&mut self, build: ExpressionBuild) -> Result<(), Failure> {
        self.expression
            .as_mut()
            .ok_or(Failure::Semantic)?
            .restore_build(build)
    }
    /// Settle the original pending expression build with its owned result.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] when no expression build was taken or
    /// another build already occupies that seat.
    pub fn finish_expression_build(&mut self, source: OwnedTerm) -> Result<(), Failure> {
        self.expression
            .as_mut()
            .ok_or(Failure::Semantic)?
            .finish_build(source)
    }
    /// Finish a ready projection under the supplied original term lease.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] for inconsistent projection state or a
    /// rejected source/lease pairing. Storage refusal returns `Ok(Some(true))`
    /// so the same projection can retry.
    pub fn finish_expression_projection(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Option<bool>, Failure> {
        let Some(expression) = self.expression.as_mut() else {
            return Ok(None);
        };
        if !expression.projection_pending() {
            return Ok(None);
        }
        expression.finish_projection(lease).map(Some)
    }
    pub fn expression_primitive_argument_count(&self) -> Option<usize> {
        self.expression.as_ref()?.primitive_argument_count()
    }
    pub fn take_expression_primitive(&mut self) -> Option<ExpressionPrimitive> {
        self.expression.as_mut()?.take_primitive()
    }
    /// Settle the original taken primitive with its result or BEAM failure.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] when no primitive was taken or another
    /// primitive still occupies that seat. A supplied primitive failure is
    /// evaluated as the expression failure rather than returned here.
    pub fn finish_expression_primitive(
        &mut self,
        result: Result<OwnedTerm, ()>,
    ) -> Result<(), Failure> {
        self.expression
            .as_mut()
            .ok_or(Failure::Semantic)?
            .finish_primitive(result)
    }

    pub fn map_finish_pending(&self) -> bool {
        self.lookup_done && self.lookup_value.is_none()
    }

    /// Publish a completed map lookup under the original term lease.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] when the pending comparison is absent or
    /// its source/lease pairing is rejected. Storage refusal returns `Ok(true)`
    /// and retains the lookup for retry.
    pub fn finish_map_lookup(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<bool, Failure> {
        if !self.map_finish_pending() {
            return Ok(false);
        }
        match self
            .pair
            .as_mut()
            .ok_or(Failure::Semantic)?
            .finish_map_lookup(lease)
        {
            Ok(value) => {
                self.lookup_value = Some(value);
                Ok(false)
            }
            Err(failure) if failure.is_storage_refusal() => Ok(true),
            Err(_) => Err(Failure::Semantic),
        }
    }

    pub fn literal_plan_pending(&self) -> bool {
        matches!(self.literal_source, Some(LiteralSource::Prepared(Some(_))))
    }

    /// Take the original prepared literal plan, if it is currently available.
    ///
    /// # Errors
    /// This phase check produces no failure. An absent or already-taken plan
    /// returns `Ok(None)`.
    pub fn take_literal_plan(&mut self) -> Result<Option<PreparedTermBuildPlan>, Failure> {
        match self.literal_source.as_mut() {
            Some(LiteralSource::Prepared(plan)) => Ok(plan.take()),
            _ => Ok(None),
        }
    }

    /// Restore a refused literal plan to its original empty prepared seat.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] when the literal is in another phase or
    /// its prepared seat is already occupied.
    pub fn restore_literal_plan(&mut self, plan: PreparedTermBuildPlan) -> Result<(), Failure> {
        match self.literal_source.as_mut() {
            Some(LiteralSource::Prepared(slot)) if slot.is_none() => {
                *slot = Some(plan);
                Ok(())
            }
            _ => Err(Failure::Semantic),
        }
    }

    /// Replace the taken literal plan with its completed owned source.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] unless the original literal plan has been
    /// taken and its prepared seat is empty.
    pub fn finish_literal_source(&mut self, source: OwnedTerm) -> Result<(), Failure> {
        if !matches!(self.literal_source, Some(LiteralSource::Prepared(None))) {
            return Err(Failure::Semantic);
        }
        self.literal_source = Some(LiteralSource::Ready(source));
        Ok(())
    }

    /// Advance the retained request within the supplied work budget.
    ///
    /// # Errors
    /// Returns [`Failure::Semantic`] for a zero work budget. Rejections reached
    /// during evaluation retain their charged work in [`Progress::Rejected`].
    pub fn resume(
        &mut self,
        workspace: &SelectedTraceMatchEvaluationWorkspace,
        cache: &mut SourceCache,
        context: expression::Context<'_>,
        budget: usize,
    ) -> Result<Progress, Failure> {
        if budget == 0 {
            return Err(Failure::Semantic);
        }
        let mut charged = 0;
        let progress = (|| {
            if let Some(expression) = self.expression.as_mut() {
                return match expression.resume(
                    workspace,
                    self.source.as_ref().ok_or(Failure::Semantic)?,
                    cache,
                    context,
                    budget,
                    workspace.is_ets_match_spec(),
                )? {
                    expression::Progress::Rejected {
                        failure,
                        work_charged,
                    } => Ok(Progress::Rejected {
                        failure,
                        work_charged,
                    }),
                    expression::Progress::Pending {
                        work_charged,
                        allocation_retry,
                    } => Ok(Progress::Pending {
                        work_charged,
                        allocation_retry,
                    }),
                    expression::Progress::Guard {
                        work_charged,
                        matched,
                    } => {
                        charged = work_charged;
                        Ok(Progress::Ready {
                            work_charged,
                            reply: self
                                .request
                                .take()
                                .ok_or(Failure::Semantic)?
                                .reply_boolean(matched),
                        })
                    }
                    expression::Progress::Body {
                        work_charged,
                        outcome,
                        result,
                    } => {
                        charged = work_charged;
                        self.body_result = result;
                        Ok(Progress::Ready {
                            work_charged,
                            reply: self
                                .request
                                .take()
                                .ok_or(Failure::Semantic)?
                                .reply_body(outcome),
                        })
                    }
                };
            }
            if let Some(LiteralSource::Building(build)) = self.literal_source.as_mut() {
                if build.is_none() {
                    *build = Some(literal::LiteralBuild::new(
                        workspace
                            .literal_cursor(self.literal_node.ok_or(Failure::Semantic)?)
                            .map_err(|_| Failure::Semantic)?,
                    ));
                }
                match build.as_mut().ok_or(Failure::Semantic)?.resume(budget) {
                    Ok(literal::Progress::Pending { work_charged }) => {
                        return Ok(Progress::Pending {
                            work_charged,
                            allocation_retry: false,
                        });
                    }
                    Ok(literal::Progress::Ready { work_charged, plan }) => {
                        self.literal_source = Some(LiteralSource::Prepared(Some(plan)));
                        return Ok(Progress::Pending {
                            work_charged,
                            allocation_retry: false,
                        });
                    }
                    Err((literal::Failure::RetainedStorage, work_charged)) => {
                        return Ok(Progress::Pending {
                            work_charged,
                            allocation_retry: true,
                        });
                    }
                    Err((literal::Failure::Storage, work_charged)) => {
                        *build = None;
                        return Ok(Progress::Pending {
                            work_charged,
                            allocation_retry: true,
                        });
                    }
                    Err((failure, work_charged)) => {
                        charged = work_charged;
                        return Err(match failure {
                            literal::Failure::Resource => Failure::Resource,
                            _ => Failure::Semantic,
                        });
                    }
                }
            }
            if matches!(self.literal_source, Some(LiteralSource::Prepared(_))) {
                return Ok(Progress::Pending {
                    work_charged: 0,
                    allocation_retry: false,
                });
            }
            if self.lookup_done {
                let Some(value) = self.lookup_value.as_mut() else {
                    return Ok(Progress::Pending {
                        work_charged: 0,
                        allocation_retry: false,
                    });
                };
                if value.is_some() && cache.entries.try_reserve(1).is_err() {
                    return Ok(Progress::Pending {
                        work_charged: 0,
                        allocation_retry: true,
                    });
                }
                let request = self.request.take().ok_or(Failure::Semantic)?;
                let SelectedTraceSemanticOperation::MapLookup { map, key } = request.operation()
                else {
                    return Err(Failure::Semantic);
                };
                let found = value.is_some();
                if let Some(value) = value.take() {
                    cache.entries.push(CacheEntry { map, key, value });
                }
                return Ok(Progress::Ready {
                    work_charged: 1,
                    reply: request.reply_boolean(found),
                });
            }
            while charged < budget && self.pair.is_none() {
                let left = self.left.as_mut().ok_or(Failure::Semantic)?;
                let right = self.right.as_mut().ok_or(Failure::Semantic)?;
                let step = if !left.complete {
                    left.step(workspace, cache)
                } else if !right.complete {
                    right.step(workspace, cache)
                } else {
                    if !left.matched || !right.matched {
                        return Ok(Progress::Rootless {
                            work_charged: charged,
                            request: self.request.take().ok_or(Failure::Semantic)?,
                        });
                    }
                    let operation = self.request.as_ref().ok_or(Failure::Semantic)?.operation();
                    let base = self.source.take().ok_or(Failure::Semantic)?;
                    if matches!(operation, SelectedTraceSemanticOperation::Describe { .. }) {
                        let source = left.resolved.take().unwrap_or(base);
                        self.pair = Some(OwnedTermExactCompareWorkspace::for_container_shape(
                            source,
                            std::mem::take(&mut left.steps),
                        ));
                    } else {
                        let (source, right_source) = match self.literal_source.take() {
                            Some(LiteralSource::Ready(right_source)) => {
                                let source = left.resolved.take().unwrap_or(base);
                                (source, right_source)
                            }
                            None => {
                                let source = left.resolved.take().unwrap_or_else(|| base.clone());
                                let right_source = right.resolved.take().unwrap_or(base);
                                (source, right_source)
                            }
                            literal_source => {
                                self.literal_source = literal_source;
                                return Err(Failure::Semantic);
                            }
                        };
                        self.pair = Some(
                            if matches!(operation, SelectedTraceSemanticOperation::MapLookup { .. })
                            {
                                OwnedTermExactCompareWorkspace::for_map_lookup(
                                    source,
                                    right_source,
                                    std::mem::take(&mut left.steps),
                                )
                            } else {
                                OwnedTermExactCompareWorkspace::new(
                                    source,
                                    right_source,
                                    std::mem::take(&mut left.steps),
                                    std::mem::take(&mut right.steps),
                                )
                            },
                        );
                    }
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
                        charged += work_charged;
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
                            work_charged: charged,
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
                    Err(failure) => {
                        charged += failure.work_charged;
                        Err(Failure::Semantic)
                    }
                };
            }
            let lookup = matches!(
                self.request.as_ref().ok_or(Failure::Semantic)?.operation(),
                SelectedTraceSemanticOperation::MapLookup { .. }
            );
            let pair = self.pair.as_mut().ok_or(Failure::Semantic)?;
            let result = if lookup {
                pair.resume_map_lookup(budget - charged)
            } else {
                pair.resume(budget - charged)
            };
            match result {
                Ok(OwnedTermExactCompareProgress::Pending { work_charged }) => {
                    Ok(Progress::Pending {
                        work_charged: charged + work_charged,
                        allocation_retry: false,
                    })
                }
                Ok(OwnedTermExactCompareProgress::Ready {
                    work_charged,
                    ordering,
                }) => {
                    if lookup {
                        self.lookup_done = true;
                        return Ok(Progress::Pending {
                            work_charged: charged + work_charged,
                            allocation_retry: false,
                        });
                    }
                    charged += work_charged;
                    let request = self.request.take().ok_or(Failure::Semantic)?;
                    Ok(Progress::Ready {
                        work_charged: charged,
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
                        charged += failure.work_charged;
                        Err(Failure::Semantic)
                    }
                }
            }
        })();
        match progress {
            Ok(progress) => Ok(progress),
            Err(failure) => Ok(Progress::Rejected {
                failure,
                work_charged: charged,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_rejection_keeps_completed_path_work() {
        use dreamvm_ets::{
            SelectedTraceMatchCompileProgress as Compile,
            SelectedTraceMatchEvaluationProgress as Evaluate,
        };
        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let atoms = dreamvm_atom_table::AtomTable::default();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let wildcard = builder.atom(erly_symbols::Atom::known("_"))?;
            let head = builder.tuple(&[wildcard])?;
            let nil = builder.nil()?;
            let clause = builder.tuple(&[head, nil, nil])?;
            let source = builder.cons(clause, nil)?;
            builder.select_result(source)
        })
        .unwrap();
        let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            &lease,
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let mut compiler = dreamvm_ets::SelectedTraceMatchCompileWorkspace::new(
            source,
            dreamvm_bif_traits::TraceMatchSpecTarget::Call,
        );
        let program = loop {
            match compiler.resume(64).unwrap() {
                Compile::Pending { .. } => {}
                Compile::NeedSourceBuild { .. } => {
                    let plan = compiler.take_source_build().unwrap();
                    let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                        &lease,
                        plan,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    )
                    .unwrap();
                    assert!(!incident);
                    compiler.finish_source_build(source).unwrap();
                }
                Compile::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap()
                }
                Compile::Ready { program, .. } => break program,
            }
        };
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        let request = loop {
            match workspace.resume(64).unwrap() {
                Evaluate::Pending { .. } => {}
                Evaluate::NeedCapacity { required, .. } => {
                    workspace.reserve_capacity(required).unwrap()
                }
                Evaluate::NeedSemantic { request, .. } => break request,
                Evaluate::Ready { .. } => {
                    panic!("the tuple head requires its original shape query")
                }
            }
        };
        assert!(matches!(
            request.operation(),
            SelectedTraceSemanticOperation::Describe { .. }
        ));
        let mut source = SourceRequest::new(request, OwnedTerm::portable_nil())
            .unwrap_or_else(|_| panic!("the exact request admits"));
        // Exercise a terminal owner rejection after its real path has advanced.
        // No callback, opcode or BEAM execution is simulated by this unit law.
        source.request = None;
        let tracee = domain.mint_pid(1, 0).unwrap();
        let progress = source.resume(
            &workspace,
            &mut SourceCache::default(),
            ExpressionContext::for_message(&tracee, &[]),
            64,
        );
        assert!(
            source.left.as_ref().unwrap().complete,
            "the original path step actually completes before rejection"
        );
        assert!(
            progress.is_ok(),
            "a terminal source rejection must retain its completed work in progress"
        );
        assert!(
            matches!(
                progress,
                Ok(Progress::Rejected {
                    failure: Failure::Semantic,
                    work_charged: 1,
                })
            ),
            "the rejected owner retains exactly its completed path step"
        );
    }
}

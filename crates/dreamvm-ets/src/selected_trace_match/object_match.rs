//! Selected ETS object matching: the bounded resumable matcher that evaluates one object against a compiled pattern.

use std::sync::Arc;

use dreamvm_term::OwnedTermBoundedVisitEvent;

// @generated-imports
use super::opcodes::SelectedTracePatternOpcode;
use super::program::{
    SelectedTraceMatchProgram, SelectedTraceProgramNode, SourceEdge, SourceNode, SourceNodeId,
    SourceNodeKind,
};

/// Host-only capacity needed by one bounded ETS object-pattern comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedEtsPatternMatchCapacity {
    pub tasks: usize,
    pub bindings: usize,
}

/// One bounded comparison step over two immutable selected owners.
#[doc(hidden)]
pub enum SelectedEtsPatternMatchProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: SelectedEtsPatternMatchCapacity,
    },
    Ready {
        work_charged: usize,
        matched: bool,
    },
}

/// A malformed source index or exhausted host capacity cannot be mistaken for
/// a nonmatching BEAM object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtsPatternMatchRejection {
    Storage,
    Projection,
    Terminal,
    EmptyWorkBudget,
}

#[derive(Clone, Copy)]
pub(crate) enum EtsMatchTask {
    Pattern {
        pattern: SourceNodeId,
        object: SourceNodeId,
    },
    Children {
        pattern_edge: Option<u32>,
        object_edge: Option<u32>,
        remaining: usize,
    },
    Exact {
        left: SourceNodeId,
        right: SourceNodeId,
        left_is_pattern: bool,
        offset: usize,
    },
    MapPairs {
        pattern_edge: Option<u32>,
        remaining: usize,
        object_map: SourceNodeId,
    },
    MapSearch {
        key: SourceNodeId,
        value: SourceNodeId,
        next_pattern_edge: Option<u32>,
        remaining_pattern_pairs: usize,
        object_map: SourceNodeId,
        candidate_edge: Option<u32>,
        offset: usize,
    },
}

/// Bounded standalone ETS pattern matcher. Pattern and object are immutable
/// `OwnedTerm` owners indexed by the selected visitor. Only rootless node and
/// event ordinals survive a yield; no owning `Term` or heap coordinate enters
/// this workspace.
#[doc(hidden)]
pub struct SelectedEtsPatternMatchWorkspace {
    pub(crate) pattern: Arc<SelectedTraceMatchProgram>,
    pub(crate) object: Arc<SelectedTraceMatchProgram>,
    pub(crate) tasks: Vec<EtsMatchTask>,
    pub(crate) bindings: Vec<Option<SourceNodeId>>,
    pub(crate) started: bool,
    pub(crate) terminal: bool,
    pub(crate) matched: bool,
}

pub(crate) fn ets_exact_event_equal(
    left: &OwnedTermBoundedVisitEvent,
    right: &OwnedTermBoundedVisitEvent,
) -> bool {
    use OwnedTermBoundedVisitEvent as Event;
    match (left, right) {
        (Event::Small(a), Event::Small(b)) => a == b,
        (Event::Atom(a), Event::Atom(b)) => a == b,
        (Event::Nil, Event::Nil) => true,
        (Event::Float(a), Event::Float(b)) => a == b,
        (
            Event::BeginBigInt {
                sign: a,
                limb_count: ac,
            },
            Event::BeginBigInt {
                sign: b,
                limb_count: bc,
            },
        ) => a == b && ac == bc,
        (Event::BigIntLimb(a), Event::BigIntLimb(b)) => a == b,
        (Event::EndBigInt, Event::EndBigInt) => true,
        (Event::Reference(a), Event::Reference(b)) => a == b,
        (Event::Port(a), Event::Port(b)) => a == b,
        (Event::Pid(a), Event::Pid(b)) => a == b,
        (Event::BeginBinary { bit_len: a, .. }, Event::BeginBinary { bit_len: b, .. }) => a == b,
        (Event::BinaryChunk { bits: a, width: aw }, Event::BinaryChunk { bits: b, width: bw }) => {
            a == b && aw == bw
        }
        (Event::EndBinary, Event::EndBinary) => true,
        (Event::BeginTuple { arity: a }, Event::BeginTuple { arity: b }) => a == b,
        (Event::BeginCons, Event::BeginCons) => true,
        (Event::BeginMap { pair_count: a }, Event::BeginMap { pair_count: b }) => a == b,
        (Event::BeginFun(a), Event::BeginFun(b)) => match (a.kind, b.kind) {
            (dreamvm_term::FunKind::Local, dreamvm_term::FunKind::Local) => {
                a.module == b.module
                    && a.index == b.index
                    && a.old_uniq == b.old_uniq
                    && a.arity == b.arity
                    && a.env_len == b.env_len
            }
            (dreamvm_term::FunKind::External, dreamvm_term::FunKind::External) => {
                a.module == b.module && a.function == b.function && a.arity == b.arity
            }
            _ => false,
        },
        (
            Event::BeginNativeRecord {
                module: am,
                name: an,
                is_exported: ae,
                field_count: ac,
            },
            Event::BeginNativeRecord {
                module: bm,
                name: bn,
                is_exported: be,
                field_count: bc,
            },
        ) => am == bm && an == bn && ae == be && ac == bc,
        (Event::NativeRecordField { atom: a, .. }, Event::NativeRecordField { atom: b, .. }) => {
            a == b
        }
        (Event::NativeRecordValue { .. }, Event::NativeRecordValue { .. }) => true,
        (Event::End, Event::End) => true,
        _ => false,
    }
}

impl SelectedEtsPatternMatchWorkspace {
    /// Join one validated pattern and one fully indexed snapshot object.
    ///
    /// # Errors
    ///
    /// Rejects programs that are not respectively an ETS pattern and object.
    pub fn new(
        pattern: Arc<SelectedTraceMatchProgram>,
        object: Arc<SelectedTraceMatchProgram>,
    ) -> Result<Self, SelectedEtsPatternMatchRejection> {
        if !pattern.ets_pattern || !object.ets_object {
            return Err(SelectedEtsPatternMatchRejection::Projection);
        }
        Ok(Self {
            pattern,
            object,
            tasks: Vec::new(),
            bindings: Vec::new(),
            started: false,
            terminal: false,
            matched: false,
        })
    }

    /// Read one completed compact binding slot in numeric label order.
    /// Unused labels allocate no slot; repeated occurrences retain one node.
    /// The returned node is qualified by the immutable object program.
    #[must_use]
    pub fn binding_node(&self, variable: usize) -> Option<SelectedTraceProgramNode> {
        if !self.terminal || !self.matched {
            return None;
        }
        self.bindings
            .get(variable)
            .copied()
            .flatten()
            .map(|node| SelectedTraceProgramNode {
                program: self.object.identity,
                ordinal: node.0,
            })
    }

    /// Number of compact binding slots, ordered by their numeric labels.
    #[must_use]
    pub fn binding_slot_count(&self) -> usize {
        self.bindings.len()
    }

    /// Retain the immutable object syntax owner while resolving binding roles.
    #[must_use]
    pub fn object_program(&self) -> Arc<SelectedTraceMatchProgram> {
        Arc::clone(&self.object)
    }

    /// Reserve only host scratch before advancing another comparison step.
    ///
    /// # Errors
    ///
    /// Reports terminal state or refused task or binding scratch allocation.
    pub fn reserve_capacity(
        &mut self,
        required: SelectedEtsPatternMatchCapacity,
    ) -> Result<(), SelectedEtsPatternMatchRejection> {
        if self.terminal {
            return Err(SelectedEtsPatternMatchRejection::Terminal);
        }
        if self.tasks.capacity() < required.tasks {
            self.tasks
                .try_reserve_exact(required.tasks - self.tasks.len())
                .map_err(|_| SelectedEtsPatternMatchRejection::Storage)?;
        }
        if self.bindings.capacity() < required.bindings {
            self.bindings
                .try_reserve_exact(required.bindings - self.bindings.len())
                .map_err(|_| SelectedEtsPatternMatchRejection::Storage)?;
        }
        Ok(())
    }

    pub(crate) fn node(
        program: &SelectedTraceMatchProgram,
        id: SourceNodeId,
    ) -> Result<&SourceNode, SelectedEtsPatternMatchRejection> {
        program
            .nodes
            .get(id.0 as usize)
            .ok_or(SelectedEtsPatternMatchRejection::Projection)
    }

    pub(crate) fn edge(
        program: &SelectedTraceMatchProgram,
        id: u32,
    ) -> Result<SourceEdge, SelectedEtsPatternMatchRejection> {
        program
            .edges
            .get(id as usize)
            .copied()
            .ok_or(SelectedEtsPatternMatchRejection::Projection)
    }

    fn events(
        program: &SelectedTraceMatchProgram,
        id: SourceNodeId,
    ) -> Result<&[OwnedTermBoundedVisitEvent], SelectedEtsPatternMatchRejection> {
        let node = Self::node(program, id)?;
        program
            .ets_events
            .as_ref()
            .and_then(|events| events.get(node.event_start..node.event_end))
            .ok_or(SelectedEtsPatternMatchRejection::Projection)
    }

    fn need_capacity(&self, work_charged: usize) -> SelectedEtsPatternMatchProgress {
        SelectedEtsPatternMatchProgress::NeedCapacity {
            work_charged,
            required: SelectedEtsPatternMatchCapacity {
                tasks: self.tasks.len().saturating_add(2),
                bindings: self.pattern.variable_slots,
            },
        }
    }

    fn finish(&mut self, work_charged: usize, matched: bool) -> SelectedEtsPatternMatchProgress {
        self.terminal = true;
        self.matched = matched;
        self.tasks.clear();
        SelectedEtsPatternMatchProgress::Ready {
            work_charged,
            matched,
        }
    }

    /// Match at most `work_budget` syntax nodes, map keys, or exact event
    /// tokens. A large Hybrid map key therefore cannot monopolize a scheduler
    /// reduction slice.
    ///
    /// # Errors
    ///
    /// Rejects terminal state, an empty budget, or an invalid node, edge,
    /// event, or binding projection in either retained program.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<SelectedEtsPatternMatchProgress, SelectedEtsPatternMatchRejection> {
        if self.terminal {
            return Err(SelectedEtsPatternMatchRejection::Terminal);
        }
        if work_budget == 0 {
            return Err(SelectedEtsPatternMatchRejection::EmptyWorkBudget);
        }
        let mut charged = 0;
        while charged < work_budget {
            if self.tasks.capacity() < self.tasks.len().saturating_add(2)
                || self.bindings.capacity() < self.pattern.variable_slots
            {
                return Ok(self.need_capacity(charged));
            }
            if !self.started {
                self.bindings.resize(self.pattern.variable_slots, None);
                self.tasks.push(EtsMatchTask::Pattern {
                    pattern: self.pattern.root,
                    object: self.object.root,
                });
                self.started = true;
                charged += 1;
                continue;
            }
            let Some(task) = self.tasks.pop() else {
                return Ok(self.finish(charged, true));
            };
            charged += 1;
            match task {
                EtsMatchTask::Pattern { pattern, object } => {
                    let pattern_node = Self::node(&self.pattern, pattern)?;
                    let object_node = Self::node(&self.object, object)?;
                    match pattern_node
                        .pattern_opcode
                        .ok_or(SelectedEtsPatternMatchRejection::Projection)?
                    {
                        SelectedTracePatternOpcode::Wildcard => {}
                        SelectedTracePatternOpcode::Bind(variable) => {
                            let index = self
                                .pattern
                                .variable_labels
                                .binary_search(&variable)
                                .map_err(|_| SelectedEtsPatternMatchRejection::Projection)?;
                            let slot = self
                                .bindings
                                .get_mut(index)
                                .ok_or(SelectedEtsPatternMatchRejection::Projection)?;
                            if let Some(previous) = *slot {
                                self.tasks.push(EtsMatchTask::Exact {
                                    left: previous,
                                    right: object,
                                    left_is_pattern: false,
                                    offset: 0,
                                });
                            } else {
                                *slot = Some(object);
                            }
                        }
                        SelectedTracePatternOpcode::Literal => {
                            self.tasks.push(EtsMatchTask::Exact {
                                left: pattern,
                                right: object,
                                left_is_pattern: true,
                                offset: 0,
                            });
                        }
                        SelectedTracePatternOpcode::Tuple => {
                            let (
                                SourceNodeKind::Tuple { arity: a },
                                SourceNodeKind::Tuple { arity: b },
                            ) = (&pattern_node.kind, &object_node.kind)
                            else {
                                return Ok(self.finish(charged, false));
                            };
                            if a != b {
                                return Ok(self.finish(charged, false));
                            }
                            self.tasks.push(EtsMatchTask::Children {
                                pattern_edge: pattern_node.first_child,
                                object_edge: object_node.first_child,
                                remaining: *a,
                            });
                        }
                        SelectedTracePatternOpcode::Cons => {
                            if !matches!(object_node.kind, SourceNodeKind::Cons) {
                                return Ok(self.finish(charged, false));
                            }
                            self.tasks.push(EtsMatchTask::Children {
                                pattern_edge: pattern_node.first_child,
                                object_edge: object_node.first_child,
                                remaining: 2,
                            });
                        }
                        SelectedTracePatternOpcode::MapSubset => {
                            let (
                                SourceNodeKind::Map { pair_count: wanted },
                                SourceNodeKind::Map {
                                    pair_count: available,
                                },
                            ) = (&pattern_node.kind, &object_node.kind)
                            else {
                                return Ok(self.finish(charged, false));
                            };
                            if wanted > available {
                                return Ok(self.finish(charged, false));
                            }
                            self.tasks.push(EtsMatchTask::MapPairs {
                                pattern_edge: pattern_node.first_child,
                                remaining: *wanted,
                                object_map: object,
                            });
                        }
                    }
                }
                EtsMatchTask::Children {
                    pattern_edge,
                    object_edge,
                    remaining,
                } => {
                    if remaining == 0 {
                        if pattern_edge.is_some() || object_edge.is_some() {
                            return Err(SelectedEtsPatternMatchRejection::Projection);
                        }
                        continue;
                    }
                    let pattern_edge = Self::edge(
                        &self.pattern,
                        pattern_edge.ok_or(SelectedEtsPatternMatchRejection::Projection)?,
                    )?;
                    let object_edge = Self::edge(
                        &self.object,
                        object_edge.ok_or(SelectedEtsPatternMatchRejection::Projection)?,
                    )?;
                    self.tasks.push(EtsMatchTask::Children {
                        pattern_edge: pattern_edge.next,
                        object_edge: object_edge.next,
                        remaining: remaining - 1,
                    });
                    self.tasks.push(EtsMatchTask::Pattern {
                        pattern: pattern_edge.child,
                        object: object_edge.child,
                    });
                }
                EtsMatchTask::Exact {
                    left,
                    right,
                    left_is_pattern,
                    offset,
                } => {
                    let left_events = Self::events(
                        if left_is_pattern {
                            &self.pattern
                        } else {
                            &self.object
                        },
                        left,
                    )?;
                    let right_events = Self::events(&self.object, right)?;
                    if left_events.len() != right_events.len() {
                        return Ok(self.finish(charged, false));
                    }
                    if offset < left_events.len() {
                        if !ets_exact_event_equal(&left_events[offset], &right_events[offset]) {
                            return Ok(self.finish(charged, false));
                        }
                        self.tasks.push(EtsMatchTask::Exact {
                            left,
                            right,
                            left_is_pattern,
                            offset: offset + 1,
                        });
                    }
                }
                EtsMatchTask::MapPairs {
                    pattern_edge,
                    remaining,
                    object_map,
                } => {
                    if remaining == 0 {
                        if pattern_edge.is_some() {
                            return Err(SelectedEtsPatternMatchRejection::Projection);
                        }
                        continue;
                    }
                    let key = Self::edge(
                        &self.pattern,
                        pattern_edge.ok_or(SelectedEtsPatternMatchRejection::Projection)?,
                    )?;
                    let value = Self::edge(
                        &self.pattern,
                        key.next
                            .ok_or(SelectedEtsPatternMatchRejection::Projection)?,
                    )?;
                    let candidate_edge = Self::node(&self.object, object_map)?.first_child;
                    self.tasks.push(EtsMatchTask::MapSearch {
                        key: key.child,
                        value: value.child,
                        next_pattern_edge: value.next,
                        remaining_pattern_pairs: remaining - 1,
                        object_map,
                        candidate_edge,
                        offset: 0,
                    });
                }
                EtsMatchTask::MapSearch {
                    key,
                    value,
                    next_pattern_edge,
                    remaining_pattern_pairs,
                    object_map,
                    candidate_edge,
                    offset,
                } => {
                    let Some(candidate_edge) = candidate_edge else {
                        return Ok(self.finish(charged, false));
                    };
                    let candidate_key = Self::edge(&self.object, candidate_edge)?;
                    let candidate_value = Self::edge(
                        &self.object,
                        candidate_key
                            .next
                            .ok_or(SelectedEtsPatternMatchRejection::Projection)?,
                    )?;
                    let left = Self::events(&self.pattern, key)?;
                    let right = Self::events(&self.object, candidate_key.child)?;
                    if left.len() == right.len()
                        && offset < left.len()
                        && ets_exact_event_equal(&left[offset], &right[offset])
                    {
                        self.tasks.push(EtsMatchTask::MapSearch {
                            key,
                            value,
                            next_pattern_edge,
                            remaining_pattern_pairs,
                            object_map,
                            candidate_edge: Some(candidate_edge),
                            offset: offset + 1,
                        });
                    } else if left.len() == right.len() && offset == left.len() {
                        self.tasks.push(EtsMatchTask::MapPairs {
                            pattern_edge: next_pattern_edge,
                            remaining: remaining_pattern_pairs,
                            object_map,
                        });
                        self.tasks.push(EtsMatchTask::Pattern {
                            pattern: value,
                            object: candidate_value.child,
                        });
                    } else {
                        self.tasks.push(EtsMatchTask::MapSearch {
                            key,
                            value,
                            next_pattern_edge,
                            remaining_pattern_pairs,
                            object_map,
                            candidate_edge: candidate_value.next,
                            offset: 0,
                        });
                    }
                }
            }
        }
        Ok(SelectedEtsPatternMatchProgress::Pending {
            work_charged: charged,
        })
    }
}

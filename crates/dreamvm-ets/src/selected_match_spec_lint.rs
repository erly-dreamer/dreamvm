//! Bounded source indexing and OTP match-specification lint diagnostics.
//!
//! `erlang:match_spec_test/3` lints before it compiles. The index and its
//! diagnostics are source-free; the original `OwnedTerm` remains the sole
//! value owner and moves to the ordinary selected compiler after linting.

use super::{
    EventSlot, SelectedTraceCallOpcode, SelectedTraceExpressionScope,
    SelectedTraceMatchCompileCapacity, SelectedTraceMatchCompileRejection, SourceIndexBuilder,
    SourceNodeId, SourceNodeKind, parse_dollar_var, selected_table_call_allowed,
    selected_trace_call_allowed_in_scope, selected_trace_call_opcode,
};
use dreamvm_bif_traits::TraceMatchSpecTarget;
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection,
};

/// The dialect passed as the third argument of `erlang:match_spec_test/3`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedMatchSpecLintDialect {
    /// Trace match specifications use a list of call arguments as input.
    Trace,
    /// Table match specifications use one table object as input.
    Table,
}

/// OTP diagnostic severity. OTP 29 currently has no call sites that emit a
/// warning, but the protocol retains the distinction present in its BIF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedMatchSpecLintSeverity {
    /// The specification cannot compile.
    Error,
    /// The specification compiles with an advisory diagnostic.
    Warning,
}

/// One source-free diagnostic in OTP emission order.
///
/// `template` is the exact `erl_db_util.c` string. A `%T` placeholder uses
/// `source_node`, while `%d` uses `number`. The interpreter follows the
/// report's parent links under its own work budget, then renders the source
/// term with its canonical formatter before building a BEAM charlist.
#[derive(Debug, PartialEq, Eq)]
pub struct SelectedMatchSpecLintDiagnostic {
    /// Error or warning.
    pub severity: SelectedMatchSpecLintSeverity,
    /// OTP's diagnostic template.
    pub template: &'static str,
    /// Rootless syntax-node ordinal for a `%T` source term.
    pub source_node: Option<u32>,
    /// Variable label or function arity for a numeric placeholder.
    pub number: Option<u32>,
}

/// Completed diagnostic pass. The source is moved to the ordinary compiler
/// after the consumer has rendered any term-bearing errors.
pub struct SelectedMatchSpecLintReport {
    /// The exact original source term, never reconstructed from the index.
    pub source: OwnedTerm,
    /// Ordered diagnostics.
    pub diagnostics: Vec<SelectedMatchSpecLintDiagnostic>,
    index: SourceIndexBuilder,
}

impl SelectedMatchSpecLintReport {
    /// Resolve one source-free parent link without walking a term or path.
    /// `None` means the ordinal is outside this retained syntax index.
    #[must_use]
    pub fn source_parent_child(&self, node: u32) -> Option<(Option<u32>, u32)> {
        let node = self.index.node(SourceNodeId(node))?;
        Some((node.parent.map(|parent| parent.0), node.parent_child))
    }
}

/// Progress of the bounded index and lint pass.
pub enum SelectedMatchSpecLintProgress {
    /// More index or diagnostic work remains.
    Pending {
        /// Work charged by this resume call.
        work_charged: usize,
    },
    /// Host-only capacity must grow before resumption.
    NeedCapacity {
        /// Work charged before requesting capacity.
        work_charged: usize,
        /// Required host-only capacities.
        required: SelectedTraceMatchCompileCapacity,
    },
    /// The caller now owns the original source and ordered diagnostics.
    Ready {
        /// Work charged by this resume call.
        work_charged: usize,
        /// Original source and ordered diagnostics.
        report: SelectedMatchSpecLintReport,
    },
}

#[derive(Clone, Copy)]
enum LintTask {
    Clause(SourceNodeId),
    Head {
        node: SourceNodeId,
        root: bool,
    },
    HeadChildren {
        edge: Option<u32>,
        remaining: usize,
        map_pairs: bool,
        map_key: bool,
    },
    Guards(SourceNodeId, bool),
    Body(SourceNodeId, bool),
    Expression(SourceNodeId, SelectedTraceExpressionScope),
    ExpressionChildren {
        edge: Option<u32>,
        remaining: usize,
        scope: SelectedTraceExpressionScope,
    },
}

enum LintPhase {
    Reading,
    Prechecking,
    Diagnosing,
    Complete,
}

/// One source-conserving match-specification lint pass.
pub struct SelectedMatchSpecLintWorkspace {
    dialect: SelectedMatchSpecLintDialect,
    cursor: Option<OwnedTermVisitCursor>,
    cursor_ready: bool,
    event: EventSlot,
    index: SourceIndexBuilder,
    tasks: Vec<LintTask>,
    diagnostics: Vec<SelectedMatchSpecLintDiagnostic>,
    bound_variables: Vec<bool>,
    clauses: Vec<SourceNodeId>,
    outer_cursor: Option<SourceNodeId>,
    trace_head_cursor: Option<SourceNodeId>,
    trace_head_original: Option<SourceNodeId>,
    next_clause: usize,
    phase: LintPhase,
}

impl SelectedMatchSpecLintWorkspace {
    /// Start without projecting or copying the owned source.
    #[must_use]
    pub fn new(source: OwnedTerm, dialect: SelectedMatchSpecLintDialect) -> Self {
        Self {
            dialect,
            cursor: Some(OwnedTermVisitCursor::new(source)),
            cursor_ready: false,
            event: EventSlot(None, None, false),
            index: SourceIndexBuilder::new(),
            tasks: Vec::new(),
            diagnostics: Vec::new(),
            bound_variables: Vec::new(),
            clauses: Vec::new(),
            outer_cursor: None,
            trace_head_cursor: None,
            trace_head_original: None,
            next_clause: 0,
            phase: LintPhase::Reading,
        }
    }

    /// Recover the unchanged source after a rejected or cancelled lint pass.
    #[must_use]
    pub fn recover_source(mut self) -> Option<OwnedTerm> {
        self.cursor.take().map(OwnedTermVisitCursor::into_source)
    }

    /// Reserve host-only capacities requested by `resume`.
    ///
    /// # Errors
    ///
    /// Reports source-cursor terminal state or allocation refusal.
    pub fn reserve_capacity(
        &mut self,
        required: SelectedTraceMatchCompileCapacity,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        if matches!(self.phase, LintPhase::Complete) {
            return Err(SelectedTraceMatchCompileRejection::Terminal);
        }
        if required.cursor_work != 0
            && let Some(cursor) = self.cursor.as_mut()
        {
            cursor.reserve_work_capacity(required.cursor_work).map_err(
                |rejection| match rejection {
                    OwnedTermVisitCursorCapacityRejection::Storage => {
                        SelectedTraceMatchCompileRejection::Storage
                    }
                    OwnedTermVisitCursorCapacityRejection::CapacityShrink
                    | OwnedTermVisitCursorCapacityRejection::Terminal => {
                        SelectedTraceMatchCompileRejection::Terminal
                    }
                },
            )?;
        }
        self.index.reserve(required)?;
        if self.tasks.capacity() < required.validation_tasks {
            self.tasks
                .try_reserve_exact(required.validation_tasks - self.tasks.len())
                .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        }
        Ok(())
    }

    fn push_error(
        &mut self,
        template: &'static str,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.diagnostics
            .try_reserve(1)
            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        self.diagnostics.push(SelectedMatchSpecLintDiagnostic {
            severity: SelectedMatchSpecLintSeverity::Error,
            template,
            source_node: None,
            number: None,
        });
        Ok(())
    }

    fn push_term_error(
        &mut self,
        template: &'static str,
        node: SourceNodeId,
        number: Option<u32>,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.diagnostics
            .try_reserve(1)
            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        self.diagnostics.push(SelectedMatchSpecLintDiagnostic {
            severity: SelectedMatchSpecLintSeverity::Error,
            template,
            source_node: Some(node.0),
            number,
        });
        Ok(())
    }

    fn push_number_error(
        &mut self,
        template: &'static str,
        number: u32,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.diagnostics
            .try_reserve(1)
            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        self.diagnostics.push(SelectedMatchSpecLintDiagnostic {
            severity: SelectedMatchSpecLintSeverity::Error,
            template,
            source_node: None,
            number: Some(number),
        });
        Ok(())
    }

    fn child(
        &self,
        node: SourceNodeId,
        ordinal: usize,
    ) -> Result<SourceNodeId, SelectedTraceMatchCompileRejection> {
        let mut edge = self
            .index
            .node(node)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
            .first_child;
        for _ in 0..ordinal {
            edge = self
                .index
                .edge(edge.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .next;
        }
        self.index
            .edge(edge.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?)
            .map(|edge| edge.child)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)
    }

    fn special_error(
        &self,
        name: &str,
        arity: usize,
        scope: SelectedTraceExpressionScope,
    ) -> Option<(&'static str, bool)> {
        let trace = self.dialect == SelectedMatchSpecLintDialect::Trace;
        let guard = scope == SelectedTraceExpressionScope::Guard;
        let (wrong_dialect, guard_context, wrong_arity, expected) = match name {
            "message" => (
                "Special form 'message' used in wrong dialect.",
                "Special form 'message' called in guard context.",
                "Special form 'message' called with wrong number of arguments in %T.",
                1,
            ),
            "return_trace" => (
                "Special form 'return_trace' used in wrong dialect.",
                "Special form 'return_trace' called in guard context.",
                "Special form 'return_trace' called with arguments in %T.",
                0,
            ),
            "exception_trace" => (
                "Special form 'exception_trace' used in wrong dialect.",
                "Special form 'exception_trace' called in guard context.",
                "Special form 'exception_trace' called with arguments in %T.",
                0,
            ),
            "display" => (
                "Special form 'display' used in wrong dialect.",
                "Special form 'display' called in guard context.",
                "Special form 'display' called with wrong number of arguments in %T.",
                1,
            ),
            "caller" => (
                "Special form 'caller' used in wrong dialect.",
                "Special form 'caller' called in guard context.",
                "Special form 'caller' called with arguments in %T.",
                0,
            ),
            "caller_line" => (
                "Special form 'caller_line' used in wrong dialect.",
                "Special form 'caller_line' called in guard context.",
                "Special form 'caller_line' called with arguments in %T.",
                0,
            ),
            "process_dump" => (
                "Special form 'process_dump' used in wrong dialect.",
                "Special form 'process_dump' called in guard context.",
                "Special form 'process_dump' called with arguments in %T.",
                0,
            ),
            "silent" => (
                "Special form 'silent' used in wrong dialect.",
                "Special form 'silent' called in guard context.",
                "Special form 'silent' called with wrong number of arguments in %T.",
                1,
            ),
            _ => return None,
        };
        if !trace {
            Some((wrong_dialect, false))
        } else if guard {
            Some((guard_context, false))
        } else if arity != expected {
            Some((wrong_arity, true))
        } else {
            None
        }
    }

    fn step(&mut self, task: LintTask) -> Result<(), SelectedTraceMatchCompileRejection> {
        match task {
            LintTask::Clause(node) => {
                self.bound_variables.fill(false);
                let (head, guards, body) = self.index.three_children(node)?;
                self.tasks
                    .try_reserve(3)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.tasks.push(LintTask::Body(body, false));
                self.tasks.push(LintTask::Guards(guards, false));
                self.tasks.push(LintTask::Head {
                    node: head,
                    root: true,
                });
            }
            LintTask::Head { node, root } => {
                let source = self
                    .index
                    .node(node)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                if self.dialect == SelectedMatchSpecLintDialect::Trace
                    && root
                    && !matches!(
                        &source.kind,
                        SourceNodeKind::Tuple { .. }
                            | SourceNodeKind::Cons
                            | SourceNodeKind::Nil
                            | SourceNodeKind::Atom(_)
                    )
                {
                    self.push_error("Match head is invalid in this context.")?;
                    return Ok(());
                }
                match &source.kind {
                    SourceNodeKind::Atom(atom) if atom.as_str() != "_" => {
                        if let Some(variable) = parse_dollar_var(atom.as_str())? {
                            let index = usize::try_from(variable)
                                .map_err(|_| SelectedTraceMatchCompileRejection::SystemLimit)?;
                            if self.bound_variables.len() <= index {
                                self.bound_variables
                                    .try_reserve(index + 1 - self.bound_variables.len())
                                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                                self.bound_variables.resize(index + 1, false);
                            }
                            self.bound_variables[index] = true;
                        }
                    }
                    SourceNodeKind::Tuple { arity } => {
                        self.tasks
                            .try_reserve(1)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::HeadChildren {
                            edge: source.first_child,
                            remaining: *arity,
                            map_pairs: false,
                            map_key: false,
                        });
                    }
                    SourceNodeKind::Cons => {
                        self.tasks
                            .try_reserve(1)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::HeadChildren {
                            edge: source.first_child,
                            remaining: 2,
                            map_pairs: false,
                            map_key: false,
                        });
                    }
                    SourceNodeKind::Map { pair_count } => {
                        self.tasks
                            .try_reserve(1)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::HeadChildren {
                            edge: source.first_child,
                            remaining: pair_count
                                .checked_mul(2)
                                .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?,
                            map_pairs: true,
                            map_key: true,
                        });
                    }
                    _ => {}
                }
            }
            LintTask::HeadChildren {
                edge,
                remaining,
                map_pairs,
                map_key,
            } => {
                if remaining == 0 {
                    return Ok(());
                }
                let source_edge = self
                    .index
                    .edge(edge.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                let child = source_edge.child;
                let next = source_edge.next;
                if map_pairs && map_key {
                    if let SourceNodeKind::Atom(atom) = &self
                        .index
                        .node(child)
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                        .kind
                    {
                        if atom.as_str() == "_" {
                            self.push_error("Underscore found in map key.")?;
                            return Ok(());
                        }
                        if parse_dollar_var(atom.as_str())?.is_some() {
                            self.push_error("Variable found in map key.")?;
                            return Ok(());
                        }
                    }
                }
                self.tasks
                    .try_reserve(2)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.tasks.push(LintTask::HeadChildren {
                    edge: next,
                    remaining: remaining - 1,
                    map_pairs,
                    map_key: map_pairs && !map_key,
                });
                self.tasks.push(LintTask::Head {
                    node: child,
                    root: false,
                });
            }
            LintTask::Guards(node, saw_expression) => {
                let kind = &self
                    .index
                    .node(node)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                    .kind;
                match kind {
                    SourceNodeKind::Nil => {}
                    SourceNodeKind::Cons => {
                        let (head, tail) = self.index.two_children(node)?;
                        self.tasks
                            .try_reserve(2)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::Guards(tail, true));
                        self.tasks.push(LintTask::Expression(
                            head,
                            SelectedTraceExpressionScope::Guard,
                        ));
                    }
                    _ => self.push_error(if saw_expression {
                        "Match expression is not a proper list."
                    } else {
                        "Match expression is not a list."
                    })?,
                }
            }
            LintTask::Body(node, saw_expression) => {
                let kind = &self
                    .index
                    .node(node)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                    .kind;
                match kind {
                    SourceNodeKind::Nil => {
                        if !saw_expression && self.dialect == SelectedMatchSpecLintDialect::Table {
                            self.push_error("Body clause does not return anything.")?;
                        }
                    }
                    SourceNodeKind::Cons => {
                        let (head, tail) = self.index.two_children(node)?;
                        self.tasks
                            .try_reserve(2)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::Body(tail, true));
                        self.tasks.push(LintTask::Expression(
                            head,
                            SelectedTraceExpressionScope::Body,
                        ));
                    }
                    _ => self.push_error(if saw_expression {
                        "Match expression is not a proper list."
                    } else {
                        "Match expression is not a list."
                    })?,
                }
            }
            LintTask::Expression(node, scope) => {
                let source = self
                    .index
                    .node(node)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                match &source.kind {
                    SourceNodeKind::Atom(atom) => {
                        if let Some(variable) = parse_dollar_var(atom.as_str())? {
                            let index = usize::try_from(variable)
                                .map_err(|_| SelectedTraceMatchCompileRejection::SystemLimit)?;
                            if !self.bound_variables.get(index).copied().unwrap_or(false) {
                                self.push_number_error("Variable $%d is unbound.", variable)?;
                            }
                        }
                    }
                    SourceNodeKind::Tuple { arity } if *arity > 0 => {
                        let operator = self.child(node, 0)?;
                        let operator_kind = &self
                            .index
                            .node(operator)
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                            .kind;
                        if *arity == 1 && matches!(operator_kind, SourceNodeKind::Tuple { .. }) {
                            let inner = self
                                .index
                                .node(operator)
                                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                            let SourceNodeKind::Tuple { arity: inner_arity } = &inner.kind else {
                                unreachable!()
                            };
                            self.tasks
                                .try_reserve(1)
                                .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                            self.tasks.push(LintTask::ExpressionChildren {
                                edge: inner.first_child,
                                remaining: *inner_arity,
                                scope,
                            });
                            return Ok(());
                        }
                        let SourceNodeKind::Atom(name) = operator_kind else {
                            self.push_term_error("%T is neither a function call, nor a tuple (tuples are written {{ ... }}).", node, None)?;
                            return Ok(());
                        };
                        let arity = *arity - 1;
                        if let Some((template, term)) =
                            self.special_error(name.as_str(), arity, scope)
                        {
                            if term {
                                self.push_term_error(template, node, None)?;
                            } else {
                                self.push_error(template)?;
                            }
                            return Ok(());
                        }
                        let target = TraceMatchSpecTarget::Call;
                        match selected_trace_call_opcode(name.as_str(), arity, target) {
                            None => {
                                self.push_term_error(
                                    "Function %T/%d does_not_exist.",
                                    operator,
                                    Some(arity as u32),
                                )?;
                                return Ok(());
                            }
                            Some(opcode)
                                if !selected_trace_call_allowed_in_scope(opcode, scope)
                                    || (self.dialect == SelectedMatchSpecLintDialect::Table
                                        && !selected_table_call_allowed(opcode)) =>
                            {
                                self.push_term_error(
                                    "Function %T/%d cannot be called in this context.",
                                    operator,
                                    Some(arity as u32),
                                )?;
                                return Ok(());
                            }
                            Some(SelectedTraceCallOpcode::Constant) => return Ok(()),
                            Some(_) => {}
                        }
                        self.tasks
                            .try_reserve(1)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::ExpressionChildren {
                            edge: self
                                .index
                                .edge(
                                    source.first_child.ok_or(
                                        SelectedTraceMatchCompileRejection::SourceProjection,
                                    )?,
                                )
                                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                                .next,
                            remaining: arity,
                            scope,
                        });
                    }
                    SourceNodeKind::Tuple { .. } => {
                        self.push_term_error("%T is neither a function call, nor a tuple (tuples are written {{ ... }}).", node, None)?;
                    }
                    SourceNodeKind::Cons => {
                        self.tasks
                            .try_reserve(1)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::ExpressionChildren {
                            edge: source.first_child,
                            remaining: 2,
                            scope,
                        });
                    }
                    SourceNodeKind::Map { pair_count } => {
                        self.tasks
                            .try_reserve(1)
                            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                        self.tasks.push(LintTask::ExpressionChildren {
                            edge: source.first_child,
                            remaining: pair_count
                                .checked_mul(2)
                                .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?,
                            scope,
                        });
                    }
                    _ => {}
                }
            }
            LintTask::ExpressionChildren {
                edge,
                remaining,
                scope,
            } => {
                if remaining == 0 {
                    return Ok(());
                }
                let source_edge = self
                    .index
                    .edge(edge.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                let child = source_edge.child;
                let next = source_edge.next;
                self.tasks
                    .try_reserve(2)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.tasks.push(LintTask::ExpressionChildren {
                    edge: next,
                    remaining: remaining - 1,
                    scope,
                });
                self.tasks.push(LintTask::Expression(child, scope));
            }
        }
        Ok(())
    }

    /// Advance the index or lint traversal by at most `work_budget` steps.
    ///
    /// # Errors
    ///
    /// Reports a malformed source projection, allocation refusal, exhausted
    /// syntax-node bound, or reuse of a completed workspace.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<SelectedMatchSpecLintProgress, SelectedTraceMatchCompileRejection> {
        if work_budget == 0 {
            return Err(SelectedTraceMatchCompileRejection::EmptyWorkBudget);
        }
        if matches!(self.phase, LintPhase::Complete) {
            return Err(SelectedTraceMatchCompileRejection::Terminal);
        }
        let mut charged = 0;
        while charged < work_budget {
            match self.phase {
                LintPhase::Reading => {
                    if let Some(event) = self.event.0.take() {
                        let required = self.index.required_for(&event);
                        if !self.index.has_capacity(required) {
                            self.event.0 = Some(event);
                            return Ok(SelectedMatchSpecLintProgress::NeedCapacity {
                                work_charged: charged,
                                required,
                            });
                        }
                        if let Err(rejection) = self.index.process(&event) {
                            self.phase = LintPhase::Complete;
                            return Err(rejection);
                        }
                        self.event.1 = None;
                        charged += 1;
                        if self.cursor_ready {
                            self.phase = LintPhase::Prechecking;
                        }
                        continue;
                    }
                    let cursor = self
                        .cursor
                        .as_mut()
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                    match cursor.resume(&mut self.event, 1) {
                        Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                            charged += work_charged;
                        }
                        Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                            work_charged,
                            required,
                        }) => {
                            charged += work_charged;
                            return Ok(SelectedMatchSpecLintProgress::NeedCapacity {
                                work_charged: charged,
                                required: self.index.capacity().merge(
                                    SelectedTraceMatchCompileCapacity {
                                        cursor_work: required,
                                        ..Default::default()
                                    },
                                ),
                            });
                        }
                        Ok(OwnedTermVisitCursorProgress::Ready { work_charged }) => {
                            charged += work_charged;
                            self.cursor_ready = true;
                            if self.event.0.is_none() {
                                self.phase = LintPhase::Prechecking;
                            }
                        }
                        Err(failure) => {
                            self.phase = LintPhase::Complete;
                            return Err(match failure.rejection {
                                OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                                    SelectedTraceMatchCompileRejection::EmptyWorkBudget
                                }
                                OwnedTermVisitCursorRejection::Storage => {
                                    SelectedTraceMatchCompileRejection::Storage
                                }
                                OwnedTermVisitCursorRejection::Terminal => {
                                    SelectedTraceMatchCompileRejection::Terminal
                                }
                                _ => SelectedTraceMatchCompileRejection::SourceProjection,
                            });
                        }
                    }
                }
                LintPhase::Prechecking => {
                    if let Some(head_tail) = self.trace_head_cursor {
                        let kind = &self
                            .index
                            .node(head_tail)
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                            .kind;
                        match kind {
                            SourceNodeKind::Cons => {
                                let (_, tail) = self.index.two_children(head_tail)?;
                                self.trace_head_cursor = Some(tail);
                            }
                            SourceNodeKind::Nil => {
                                self.trace_head_cursor = None;
                                self.trace_head_original = None;
                            }
                            SourceNodeKind::Atom(atom) if atom.as_str() == "_" => {
                                self.trace_head_cursor = None;
                                self.trace_head_original = None;
                            }
                            _ => {
                                self.push_term_error(
                                    "Match expression part %T is not a proper list.",
                                    self.trace_head_original.ok_or(
                                        SelectedTraceMatchCompileRejection::SourceProjection,
                                    )?,
                                    None,
                                )?;
                                self.phase = LintPhase::Diagnosing;
                            }
                        }
                        charged += 1;
                        continue;
                    }
                    if let Some(node) = self.outer_cursor {
                        let kind = &self
                            .index
                            .node(node)
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                            .kind;
                        match kind {
                            SourceNodeKind::Cons => {
                                let (clause, tail) = self.index.two_children(node)?;
                                if !matches!(
                                    &self
                                        .index
                                        .node(clause)
                                        .ok_or(
                                            SelectedTraceMatchCompileRejection::SourceProjection
                                        )?
                                        .kind,
                                    SourceNodeKind::Tuple { arity: 3 }
                                ) {
                                    self.push_error(
                                        "Match program part is not a tuple of arity 3.",
                                    )?;
                                    self.phase = LintPhase::Diagnosing;
                                } else {
                                    self.clauses
                                        .try_reserve(1)
                                        .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                                    self.clauses.push(clause);
                                    self.outer_cursor = Some(tail);
                                    if self.dialect == SelectedMatchSpecLintDialect::Trace {
                                        let head = self.child(clause, 0)?;
                                        if matches!(&self.index.node(head)
                                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?.kind,
                                            SourceNodeKind::Cons) {
                                            self.trace_head_cursor = Some(head);
                                            self.trace_head_original = Some(head);
                                        }
                                    }
                                }
                            }
                            SourceNodeKind::Nil => {
                                self.outer_cursor = None;
                                self.phase = LintPhase::Diagnosing;
                            }
                            _ => {
                                self.push_error("Match programs are not in a proper list.")?;
                                self.phase = LintPhase::Diagnosing;
                            }
                        }
                        charged += 1;
                        continue;
                    }
                    let root = self
                        .index
                        .root
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                    let kind = &self
                        .index
                        .node(root)
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                        .kind;
                    if matches!(kind, SourceNodeKind::Cons | SourceNodeKind::Nil) {
                        self.outer_cursor = Some(root);
                    } else {
                        self.push_error("Match programs are not in a list.")?;
                        self.phase = LintPhase::Diagnosing;
                    }
                    self.index.root = None;
                    charged += 1;
                }
                LintPhase::Diagnosing => {
                    if self.tasks.is_empty() {
                        if self.diagnostics.is_empty() && self.next_clause < self.clauses.len() {
                            let clause = self.clauses[self.next_clause];
                            self.tasks
                                .try_reserve(1)
                                .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                            self.tasks.push(LintTask::Clause(clause));
                            self.next_clause += 1;
                            charged += 1;
                            continue;
                        }
                        self.phase = LintPhase::Complete;
                        let source = self
                            .cursor
                            .take()
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                            .into_source();
                        return Ok(SelectedMatchSpecLintProgress::Ready {
                            work_charged: charged,
                            report: SelectedMatchSpecLintReport {
                                source,
                                diagnostics: std::mem::take(&mut self.diagnostics),
                                index: std::mem::replace(
                                    &mut self.index,
                                    SourceIndexBuilder::new(),
                                ),
                            },
                        });
                    }
                    let task = self.tasks.pop().expect("nonempty lint work stack");
                    let prior_diagnostics = self.diagnostics.len();
                    if let Err(rejection) = self.step(task) {
                        self.tasks.push(task);
                        if rejection != SelectedTraceMatchCompileRejection::Storage {
                            self.phase = LintPhase::Complete;
                        }
                        return Err(rejection);
                    }
                    if self.diagnostics.len() != prior_diagnostics
                        && matches!(
                            task,
                            LintTask::Head { .. }
                                | LintTask::HeadChildren { .. }
                                | LintTask::Guards(_, _)
                                | LintTask::Body(_, _)
                        )
                    {
                        self.tasks.clear();
                    }
                    charged += 1;
                }
                LintPhase::Complete => unreachable!(),
            }
        }
        Ok(SelectedMatchSpecLintProgress::Pending {
            work_charged: charged,
        })
    }
}

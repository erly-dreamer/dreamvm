//! Bounded source indexing and OTP match-specification lint diagnostics.
//!
//! `erlang:match_spec_test/3` lints before it compiles. The index and its
//! diagnostics are source-free; the original `OwnedTerm` remains the sole
//! value owner and moves to the ordinary selected compiler after linting.

use super::{
    EventSlot, MAX_SELECTED_TRACE_PATTERN_NODES, MAX_SELECTED_TRACE_VARIABLES,
    SelectedTraceCallOpcode, SelectedTraceExpressionScope, SelectedTraceMatchCompileCapacity,
    SelectedTraceMatchCompileRejection, SourceIndexBuilder, SourceNodeId, SourceNodeKind,
    SourceNormalization, SourceNormalizationProgress, bounded_event_begins_node,
    parse_ets_dollar_var, selected_table_call_allowed, selected_trace_call_allowed_in_scope,
    selected_trace_call_opcode,
};
use dreamvm_bif_traits::TraceMatchSpecTarget;
use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermNodeSource,
    OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};

// Pinned OTP 29 erl_map.h MAP_SMALL_MAP_LIMIT. `dmc_map` visits only the
// values of a flatmap, in reverse key-seat order.
const OTP_FLATMAP_PAIR_LIMIT: usize = 32;
use erly_symbols::Atom;
use std::collections::HashMap;
use std::sync::Arc;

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
    /// Outer syntax failed before the match compiler could start.
    pub precheck_failed: bool,
    index: SourceIndexBuilder,
    original_source: Option<OwnedTerm>,
}

/// Ordered lint metadata after its original source moves to the compiler.
pub struct SelectedMatchSpecLintIndexedDiagnostics {
    /// OTP diagnostics in emission order.
    pub diagnostics: Vec<SelectedMatchSpecLintDiagnostic>,
    /// Outer syntax failed before the compiler may run.
    pub precheck_failed: bool,
    index: SourceIndexBuilder,
}

impl SelectedMatchSpecLintIndexedDiagnostics {
    /// Reattach the original source recovered from a rejected compiler.
    #[must_use]
    pub fn with_source(self, source: OwnedTerm) -> SelectedMatchSpecLintReport {
        SelectedMatchSpecLintReport {
            source,
            diagnostics: self.diagnostics,
            precheck_failed: self.precheck_failed,
            index: self.index,
            original_source: None,
        }
    }

    /// Resolve one syntax parent link without opening the source.
    #[must_use]
    pub fn source_parent_child(&self, node: u32) -> Option<(Option<u32>, u32)> {
        let node = self.index.node(SourceNodeId(node))?;
        Some((node.parent.map(|parent| parent.0), node.parent_child))
    }
}

impl SelectedMatchSpecLintReport {
    /// Open a bounded projection of the exact source node named by one `%T`
    /// diagnostic. The cursor retains only canonical node ownership and does
    /// not build a path or traverse descendants after finding that node.
    ///
    /// # Errors
    /// Rejects an ordinal absent from this report's original syntax index.
    pub fn diagnostic_node_cursor(
        &self,
        ordinal: u32,
    ) -> Result<SelectedMatchSpecDiagnosticNodeCursor, SelectedMatchSpecDiagnosticNodeRejection>
    {
        if self.index.node(SourceNodeId(ordinal)).is_none() {
            return Err(SelectedMatchSpecDiagnosticNodeRejection::InvalidNode);
        }
        Ok(SelectedMatchSpecDiagnosticNodeCursor {
            cursor: OwnedTermVisitCursor::new(self.source.clone()),
            capture: DiagnosticNodeCapture {
                target: ordinal,
                next: 0,
                pending: None,
                found: None,
            },
            terminal: false,
        })
    }

    pub(super) fn take_original_source(&mut self) -> Option<OwnedTerm> {
        self.original_source.take()
    }

    /// Move the sole original source to the selected compiler, retaining only
    /// source-free diagnostic ordinals for later rendering.
    pub fn into_compiler_source(self) -> (OwnedTerm, SelectedMatchSpecLintIndexedDiagnostics) {
        (
            self.source,
            SelectedMatchSpecLintIndexedDiagnostics {
                diagnostics: self.diagnostics,
                precheck_failed: self.precheck_failed,
                index: self.index,
            },
        )
    }

    /// Resolve one source-free parent link without walking a term or path.
    /// `None` means the ordinal is outside this retained syntax index.
    #[must_use]
    pub fn source_parent_child(&self, node: u32) -> Option<(Option<u32>, u32)> {
        let node = self.index.node(SourceNodeId(node))?;
        Some((node.parent.map(|parent| parent.0), node.parent_child))
    }
}

/// One bounded observation of a term-bearing match-spec diagnostic source.
pub struct SelectedMatchSpecDiagnosticNodeCursor {
    cursor: OwnedTermVisitCursor,
    capture: DiagnosticNodeCapture,
    terminal: bool,
}

struct DiagnosticNodeCapture {
    target: u32,
    next: u32,
    pending: Option<OwnedTermNodeSource>,
    found: Option<OwnedTermNodeSource>,
}

impl OwnedTermBoundedVisitor for DiagnosticNodeCapture {
    type Error = ();

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        if bounded_event_begins_node(&event) {
            let source = self
                .pending
                .take()
                .expect("one emitted node has one source");
            if self.next == self.target {
                self.found = Some(source);
            }
            self.next = self.next.saturating_add(1);
        }
        Ok(())
    }

    fn retain_owned_nodes(&self) -> bool {
        true
    }

    fn visit_owned_node(&mut self, node: OwnedTermNodeSource) -> Result<(), Self::Error> {
        // A capacity refusal can replay this un-emitted node. Its ordinal
        // advances only when the matching semantic event is delivered.
        self.pending = Some(node);
        Ok(())
    }
}

/// Typed refusal from the bounded source-node cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedMatchSpecDiagnosticNodeRejection {
    /// The report did not name this source node.
    InvalidNode,
    /// Host-only cursor storage could not be admitted.
    Storage,
    /// The original graph could not be projected.
    SourceProjection,
    /// The cursor was resumed after its result was transferred.
    Terminal,
}

/// One charged step or exact node owner from diagnostic projection.
pub enum SelectedMatchSpecDiagnosticNodeProgress {
    /// More original-source traversal remains.
    Pending {
        /// Original-source visit events consumed by this resume call.
        work_charged: usize,
    },
    /// Reserve this host-only cursor capacity before retrying.
    NeedCapacity {
        /// Events consumed before the capacity request.
        work_charged: usize,
        /// Host cursor entries needed to visit the next node.
        required: usize,
    },
    /// The canonical source node was found.
    Ready {
        /// Events consumed through the selected node.
        work_charged: usize,
        /// The original-source node owner for diagnostic term printing.
        source: OwnedTermNodeSource,
    },
}

impl SelectedMatchSpecDiagnosticNodeCursor {
    /// Reserve only the cursor's requested host scratch.
    ///
    /// # Errors
    /// Rejects storage refusal or a retired cursor.
    pub fn reserve_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), SelectedMatchSpecDiagnosticNodeRejection> {
        if self.terminal {
            return Err(SelectedMatchSpecDiagnosticNodeRejection::Terminal);
        }
        self.cursor
            .reserve_work_capacity(required)
            .map_err(|rejection| match rejection {
                OwnedTermVisitCursorCapacityRejection::Storage => {
                    SelectedMatchSpecDiagnosticNodeRejection::Storage
                }
                OwnedTermVisitCursorCapacityRejection::CapacityShrink
                | OwnedTermVisitCursorCapacityRejection::Terminal => {
                    SelectedMatchSpecDiagnosticNodeRejection::Terminal
                }
            })
    }

    /// Visit at most `work_budget` original syntax nodes and edges.
    ///
    /// # Errors
    /// Reports source or storage failure without publishing an approximate
    /// diagnostic term.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<SelectedMatchSpecDiagnosticNodeProgress, SelectedMatchSpecDiagnosticNodeRejection>
    {
        if self.terminal || work_budget == 0 {
            return Err(SelectedMatchSpecDiagnosticNodeRejection::Terminal);
        }
        let progress = self
            .cursor
            .resume(&mut self.capture, work_budget)
            .map_err(|failure| match failure.rejection {
                OwnedTermVisitCursorRejection::Storage => {
                    SelectedMatchSpecDiagnosticNodeRejection::Storage
                }
                OwnedTermVisitCursorRejection::Terminal => {
                    SelectedMatchSpecDiagnosticNodeRejection::Terminal
                }
                _ => SelectedMatchSpecDiagnosticNodeRejection::SourceProjection,
            })?;
        let charged = match progress {
            OwnedTermVisitCursorProgress::Pending { work_charged }
            | OwnedTermVisitCursorProgress::NeedCapacity { work_charged, .. }
            | OwnedTermVisitCursorProgress::Ready { work_charged } => work_charged,
        };
        if let Some(source) = self.capture.found.take() {
            self.terminal = true;
            return Ok(SelectedMatchSpecDiagnosticNodeProgress::Ready {
                work_charged: charged,
                source,
            });
        }
        match progress {
            OwnedTermVisitCursorProgress::Pending { .. } => {
                Ok(SelectedMatchSpecDiagnosticNodeProgress::Pending {
                    work_charged: charged,
                })
            }
            OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                Ok(SelectedMatchSpecDiagnosticNodeProgress::NeedCapacity {
                    work_charged: charged,
                    required,
                })
            }
            OwnedTermVisitCursorProgress::Ready { .. } => {
                self.terminal = true;
                Err(SelectedMatchSpecDiagnosticNodeRejection::InvalidNode)
            }
        }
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
    /// Build the normalized execution source under the original caller.
    NeedSourceBuild {
        /// Exact work charged before yielding the prepared build.
        work_charged: usize,
    },
    /// Source preparation rejected after consuming work.
    Rejected {
        /// Typed rejection and its original preparation debit.
        failure: super::SelectedTraceMatchCompileFailure,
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
    CollectReverse {
        edge: Option<u32>,
        remaining: usize,
        base: usize,
        scope: SelectedTraceExpressionScope,
    },
    CollectFlatMapValues {
        edge: Option<u32>,
        remaining_pairs: usize,
        base: usize,
        scope: SelectedTraceExpressionScope,
    },
    EmitReverse {
        base: usize,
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
    // A label occupies one slot irrespective of its numeric value. The
    // generation retires one clause without scanning all prior labels.
    bound_variables: HashMap<u32, u32>,
    bound_generation: u32,
    bound_count: usize,
    reverse_children: Vec<SourceNodeId>,
    clauses: Vec<SourceNodeId>,
    outer_cursor: Option<SourceNodeId>,
    outer_list_prechecked: bool,
    trace_head_cursor: Option<SourceNodeId>,
    trace_head_original: Option<SourceNodeId>,
    next_clause: usize,
    phase: LintPhase,
    original_source: Option<OwnedTerm>,
    normalization: Option<SourceNormalization>,
    normalization_done: bool,
    variable_translation: Option<Arc<Vec<(u32, Atom)>>>,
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
            bound_variables: HashMap::new(),
            bound_generation: 0,
            bound_count: 0,
            reverse_children: Vec::new(),
            clauses: Vec::new(),
            outer_cursor: None,
            outer_list_prechecked: false,
            trace_head_cursor: None,
            trace_head_original: None,
            next_clause: 0,
            phase: LintPhase::Reading,
            original_source: None,
            normalization: None,
            normalization_done: false,
            variable_translation: None,
        }
    }

    /// Recover the unchanged source after a rejected or cancelled lint pass.
    #[must_use]
    pub fn recover_source(mut self) -> Option<OwnedTerm> {
        self.cursor
            .take()
            .map(OwnedTermVisitCursor::into_source)
            .or_else(|| {
                self.normalization
                    .as_ref()
                    .map(SourceNormalization::original)
            })
    }

    /// Whether the original execution-source build needs materialization.
    #[doc(hidden)]
    pub(super) fn source_build_pending(&self) -> bool {
        self.normalization
            .as_ref()
            .is_some_and(SourceNormalization::build_pending)
    }

    pub(super) fn take_source_build(&mut self) -> Option<dreamvm_term::PreparedTermBuildPlan> {
        self.normalization.as_mut()?.take_build()
    }

    pub(super) fn restore_source_build(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.normalization
            .as_mut()
            .ok_or(SelectedTraceMatchCompileRejection::Terminal)?
            .restore_build(plan)
    }

    pub(super) fn finish_source_build(
        &mut self,
        source: OwnedTerm,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        let normalized = self
            .normalization
            .take()
            .ok_or(SelectedTraceMatchCompileRejection::Terminal)?
            .finish(source)?;
        self.original_source = Some(normalized.original);
        self.variable_translation = Some(normalized.atoms);
        self.normalization_done = true;
        self.cursor = Some(OwnedTermVisitCursor::new(normalized.source));
        self.cursor_ready = false;
        self.event.0 = None;
        self.event.1 = None;
        self.index.reset();
        self.tasks.clear();
        self.diagnostics.clear();
        self.bound_variables.clear();
        self.bound_generation = 0;
        self.bound_count = 0;
        self.reverse_children.clear();
        self.clauses.clear();
        self.outer_cursor = None;
        self.outer_list_prechecked = false;
        self.trace_head_cursor = None;
        self.trace_head_original = None;
        self.next_clause = 0;
        self.phase = LintPhase::Reading;
        Ok(())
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
            number: Some(
                self.variable_translation
                    .as_ref()
                    .and_then(|labels| labels.get(number as usize))
                    .map_or(number, |(original, _)| *original),
            ),
        });
        Ok(())
    }

    fn first_child(
        &self,
        node: SourceNodeId,
    ) -> Result<SourceNodeId, SelectedTraceMatchCompileRejection> {
        let edge = self
            .index
            .node(node)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
            .first_child
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        self.index
            .edge(edge)
            .map(|edge| edge.child)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)
    }

    fn bind_variable(&mut self, variable: u32) -> Result<(), SelectedTraceMatchCompileRejection> {
        if self.variable_is_bound(variable) {
            return Ok(());
        }
        let limit = match self.dialect {
            SelectedMatchSpecLintDialect::Trace => MAX_SELECTED_TRACE_VARIABLES,
            SelectedMatchSpecLintDialect::Table => MAX_SELECTED_TRACE_PATTERN_NODES,
        };
        if self.bound_count >= limit {
            return Err(SelectedTraceMatchCompileRejection::SystemLimit);
        }
        if !self.bound_variables.contains_key(&variable) {
            self.bound_variables
                .try_reserve(1)
                .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        }
        self.bound_variables.insert(variable, self.bound_generation);
        self.bound_count += 1;
        Ok(())
    }

    fn variable_is_bound(&self, variable: u32) -> bool {
        self.bound_variables.get(&variable) == Some(&self.bound_generation)
    }

    fn parse_variable(
        &self,
        name: &str,
    ) -> Result<Option<u32>, SelectedTraceMatchCompileRejection> {
        match self.dialect {
            SelectedMatchSpecLintDialect::Trace => parse_ets_dollar_var(name),
            SelectedMatchSpecLintDialect::Table => parse_ets_dollar_var(name),
        }
    }

    fn special_error(
        &self,
        name: &str,
        arity: usize,
        scope: SelectedTraceExpressionScope,
    ) -> Option<(&'static str, bool)> {
        let trace = self.dialect == SelectedMatchSpecLintDialect::Trace;
        let guard = scope == SelectedTraceExpressionScope::Guard;
        match name {
            "const" if arity != 1 => {
                return Some((
                    "Special form 'const' called with more than one argument in %T.",
                    true,
                ));
            }
            "self" if arity != 0 => {
                return Some(("Special form 'self' called with arguments in %T.", true));
            }
            "and" if arity == 0 => {
                return Some(("Special form 'and' called without arguments in %T.", true));
            }
            "or" if arity == 0 => {
                return Some(("Special form 'or' called without arguments in %T.", true));
            }
            "andalso" | "andthen" if arity == 0 => {
                return Some((
                    "Special form 'andalso' called without arguments in %T.",
                    true,
                ));
            }
            "orelse" if arity == 0 => {
                return Some((
                    "Special form 'orelse' called without arguments in %T.",
                    true,
                ));
            }
            "is_seq_trace" => {
                return if !trace {
                    Some(("Special form 'is_seq_trace' used in wrong dialect.", false))
                } else if arity != 0 {
                    Some((
                        "Special form 'is_seq_trace' called with arguments in %T.",
                        true,
                    ))
                } else {
                    None
                };
            }
            "set_seq_token" => {
                return if !trace {
                    Some(("Special form 'set_seq_trace' used in wrong dialect.", false))
                } else if guard {
                    Some((
                        "Special form 'set_seq_trace' called in guard context.",
                        false,
                    ))
                } else if arity != 2 {
                    Some((
                        "Special form 'set_seq_token' called with wrong number of arguments in %T.",
                        true,
                    ))
                } else {
                    None
                };
            }
            "get_seq_token" => {
                return if !trace {
                    Some(("Special form 'get_seq_token' used in wrong dialect.", false))
                } else if guard {
                    Some((
                        "Special form 'get_seq_token' called in guard context.",
                        false,
                    ))
                } else if arity != 0 {
                    Some((
                        "Special form 'get_seq_token' called with arguments in %T.",
                        true,
                    ))
                } else {
                    None
                };
            }
            "enable_trace" | "disable_trace" | "trace" => {
                let (wrong_dialect, guard_context, wrong_arity, valid) = match name {
                    "enable_trace" => (
                        "Special form 'enable_trace' used in wrong dialect.",
                        "Special form 'enable_trace' called in guard context.",
                        "Special form 'enable_trace' called with wrong number of arguments in %T.",
                        arity == 1 || arity == 2,
                    ),
                    "disable_trace" => (
                        "Special form 'disable_trace' used in wrong dialect.",
                        "Special form 'disable_trace' called in guard context.",
                        "Special form 'disable_trace' called with wrong number of arguments in %T.",
                        arity == 1 || arity == 2,
                    ),
                    _ => (
                        "Special form 'trace' used in wrong dialect.",
                        "Special form 'trace' called in guard context.",
                        "Special form 'trace' called with wrong number of arguments in %T.",
                        arity == 2 || arity == 3,
                    ),
                };
                return if !trace {
                    Some((wrong_dialect, false))
                } else if guard {
                    Some((guard_context, false))
                } else if !valid {
                    Some((wrong_arity, true))
                } else {
                    None
                };
            }
            _ => {}
        }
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
            "current_stacktrace" => (
                "Special form 'current_stacktrace' used in wrong dialect.",
                "Special form 'current_stacktrace' called in guard context.",
                "Special form 'current_stacktrace' called with wrong number of arguments in %T.",
                arity.min(1),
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
                let next_generation = self
                    .bound_generation
                    .checked_add(1)
                    .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
                let (head, guards, body) = self.index.three_children(node)?;
                self.tasks
                    .try_reserve(3)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.bound_generation = next_generation;
                self.bound_count = 0;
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
                        if let Some(variable) = self.parse_variable(atom.as_str())? {
                            self.bind_variable(variable)?;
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
                if map_pairs
                    && map_key
                    && let SourceNodeKind::Atom(atom) = &self
                        .index
                        .node(child)
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                        .kind
                {
                    if atom.as_str() == "_" {
                        self.push_error("Underscore found in map key.")?;
                        return Ok(());
                    }
                    if parse_ets_dollar_var(atom.as_str())?.is_some() {
                        self.push_error("Variable found in map key.")?;
                        return Ok(());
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
                if !map_pairs || !map_key {
                    self.tasks.push(LintTask::Head {
                        node: child,
                        root: false,
                    });
                }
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
                        if let Some(variable) = self.parse_variable(atom.as_str())?
                            && !self.variable_is_bound(variable)
                        {
                            self.push_number_error("Variable $%d is unbound.", variable)?;
                        }
                    }
                    SourceNodeKind::Tuple { arity } if *arity > 0 => {
                        let operator = self.first_child(node)?;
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
                            self.tasks.push(LintTask::CollectReverse {
                                edge: inner.first_child,
                                remaining: *inner_arity,
                                base: self.reverse_children.len(),
                                scope,
                            });
                            return Ok(());
                        }
                        let SourceNodeKind::Atom(name) = operator_kind else {
                            self.push_term_error("%T is neither a function call, nor a tuple (tuples are written {{ ... }}).", node, None)?;
                            return Ok(());
                        };
                        // OTP dmc_expr admits a function atom only when it is
                        // not a numbered match variable, including after the
                        // conditional whole-source rewrite.
                        if parse_ets_dollar_var(name.as_str())?.is_some() {
                            self.push_term_error("%T is neither a function call, nor a tuple (tuples are written {{ ... }}).", node, None)?;
                            return Ok(());
                        }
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
                        if name.as_str() == "current_stacktrace" && arity == 1 {
                            let argument_edge =
                                self.index
                                    .edge(source.first_child.ok_or(
                                        SelectedTraceMatchCompileRejection::SourceProjection,
                                    )?)
                                    .and_then(|edge| edge.next)
                                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                            let argument = self
                                .index
                                .edge(argument_edge)
                                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                                .child;
                            match &self
                                .index
                                .node(argument)
                                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                                .kind
                            {
                                SourceNodeKind::Small(value) if *value < 0 => {
                                    self.push_error("Special form 'current_stacktrace' called with negative integer argument.")?;
                                    return Ok(());
                                }
                                SourceNodeKind::Small(_) => return Ok(()),
                                _ => {
                                    self.push_error("Special form 'current_stacktrace' called with non small argument.")?;
                                    return Ok(());
                                }
                            }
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
                        let argument_edge = self
                            .index
                            .edge(
                                source
                                    .first_child
                                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
                            )
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                            .next;
                        if matches!(name.as_str(), "andalso" | "andthen" | "orelse") {
                            self.tasks.push(LintTask::ExpressionChildren {
                                edge: argument_edge,
                                remaining: arity,
                                scope,
                            });
                        } else {
                            self.tasks.push(LintTask::CollectReverse {
                                edge: argument_edge,
                                remaining: arity,
                                base: self.reverse_children.len(),
                                scope,
                            });
                        }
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
                        if *pair_count <= OTP_FLATMAP_PAIR_LIMIT {
                            // OTP `dmc_map` uses `dmc_array` for flatmap
                            // values, last key seat first. Keys are literals.
                            self.tasks.push(LintTask::CollectFlatMapValues {
                                edge: source.first_child,
                                remaining_pairs: *pair_count,
                                base: self.reverse_children.len(),
                                scope,
                            });
                        } else {
                            self.tasks.push(LintTask::ExpressionChildren {
                                edge: source.first_child,
                                remaining: pair_count
                                    .checked_mul(2)
                                    .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?,
                                scope,
                            });
                        }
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
            LintTask::CollectReverse {
                edge,
                remaining,
                base,
                scope,
            } => {
                if remaining == 0 {
                    self.tasks
                        .try_reserve(1)
                        .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                    self.tasks.push(LintTask::EmitReverse { base, scope });
                    return Ok(());
                }
                let source_edge = self
                    .index
                    .edge(edge.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                self.tasks
                    .try_reserve(1)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.reverse_children
                    .try_reserve(1)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.reverse_children.push(source_edge.child);
                self.tasks.push(LintTask::CollectReverse {
                    edge: source_edge.next,
                    remaining: remaining - 1,
                    base,
                    scope,
                });
            }
            LintTask::CollectFlatMapValues {
                edge,
                remaining_pairs,
                base,
                scope,
            } => {
                if remaining_pairs == 0 {
                    self.tasks
                        .try_reserve(1)
                        .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                    self.tasks.push(LintTask::EmitReverse { base, scope });
                    return Ok(());
                }
                let key_edge = self
                    .index
                    .edge(edge.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                let value_edge = self
                    .index
                    .edge(
                        key_edge
                            .next
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
                    )
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                self.tasks
                    .try_reserve(1)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.reverse_children
                    .try_reserve(1)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                self.reverse_children.push(value_edge.child);
                self.tasks.push(LintTask::CollectFlatMapValues {
                    edge: value_edge.next,
                    remaining_pairs: remaining_pairs - 1,
                    base,
                    scope,
                });
            }
            LintTask::EmitReverse { base, scope } => {
                if self.reverse_children.len() == base {
                    return Ok(());
                }
                if self.reverse_children.len() < base {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                }
                self.tasks
                    .try_reserve(2)
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                let child = self
                    .reverse_children
                    .pop()
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                self.tasks.push(LintTask::EmitReverse { base, scope });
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
    ///
    /// # Panics
    /// Panics only if a private phase invariant is broken: `Diagnosing` has
    /// confirmed a nonempty task stack before popping it, and `Complete` is
    /// rejected before entering the traversal loop.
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
            if let Some(normalization) = self.normalization.as_mut() {
                return match normalization.resume(&self.index, work_budget - charged) {
                    Ok(SourceNormalizationProgress::Pending { work_charged }) => {
                        Ok(SelectedMatchSpecLintProgress::Pending {
                            work_charged: charged + work_charged,
                        })
                    }
                    Ok(SourceNormalizationProgress::NeedBuild { work_charged }) => {
                        Ok(SelectedMatchSpecLintProgress::NeedSourceBuild {
                            work_charged: charged + work_charged,
                        })
                    }
                    Err(mut failure) => {
                        failure.work_charged += charged;
                        self.phase = LintPhase::Complete;
                        Ok(SelectedMatchSpecLintProgress::Rejected { failure })
                    }
                };
            }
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
                        if !self.outer_list_prechecked {
                            match kind {
                                SourceNodeKind::Cons => {
                                    let (_, tail) = self.index.two_children(node)?;
                                    self.outer_cursor = Some(tail);
                                }
                                SourceNodeKind::Nil => {
                                    self.outer_list_prechecked = true;
                                    self.outer_cursor = self.index.root;
                                }
                                _ => {
                                    self.push_error("Match programs are not in a proper list.")?;
                                    self.phase = LintPhase::Diagnosing;
                                }
                            }
                            charged += 1;
                            continue;
                        }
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
                                        let head = self.first_child(clause)?;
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
                    if matches!(kind, SourceNodeKind::Cons) {
                        self.outer_cursor = Some(root);
                    } else {
                        self.push_error("Match programs are not in a list.")?;
                        self.phase = LintPhase::Diagnosing;
                    }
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
                                original_source: self.original_source.take(),
                                precheck_failed: self.next_clause == 0
                                    && !self.diagnostics.is_empty(),
                                diagnostics: std::mem::take(&mut self.diagnostics),
                                index: std::mem::replace(
                                    &mut self.index,
                                    SourceIndexBuilder::new(),
                                ),
                            },
                        });
                    }
                    let task = self.tasks.pop().expect("nonempty lint work stack");
                    if !self.normalization_done
                        && let LintTask::Head { node, .. } = task
                        && let Some(super::SourceNode {
                            kind: SourceNodeKind::Atom(atom),
                            ..
                        }) = self.index.node(node)
                        && parse_ets_dollar_var(atom.as_str())?.is_some_and(|label| label >= 25)
                    {
                        let source = self
                            .cursor
                            .take()
                            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                            .into_source();
                        self.normalization = Some(SourceNormalization::new(source));
                        charged += 1;
                        continue;
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    #[test]
    fn diagnostic_node_cursor_retains_exact_source_without_path_walk() {
        let mut lint = SelectedMatchSpecLintWorkspace::new(
            OwnedTerm::portable_nil(),
            SelectedMatchSpecLintDialect::Table,
        );
        let report = loop {
            match lint.resume(1).unwrap() {
                SelectedMatchSpecLintProgress::NeedSourceBuild { .. } => {
                    panic!("this source does not trigger match-variable rewriting")
                }
                SelectedMatchSpecLintProgress::Rejected { failure } => {
                    panic!("unexpected source rejection: {failure:?}")
                }
                SelectedMatchSpecLintProgress::Pending { .. } => {}
                SelectedMatchSpecLintProgress::NeedCapacity { required, .. } => {
                    lint.reserve_capacity(required).unwrap();
                }
                SelectedMatchSpecLintProgress::Ready { report, .. } => break report,
            }
        };
        assert!(matches!(
            report.diagnostic_node_cursor(1),
            Err(SelectedMatchSpecDiagnosticNodeRejection::InvalidNode)
        ));
        let mut cursor = report.diagnostic_node_cursor(0).unwrap();
        // Opening retains the source without allocating traversal scratch.
        // Its first capacity request consumes no node or work budget.
        assert!(matches!(
            cursor.resume(1).unwrap(),
            SelectedMatchSpecDiagnosticNodeProgress::NeedCapacity {
                work_charged: 0,
                required: 1,
            }
        ));
        cursor.reserve_capacity(1).unwrap();
        match cursor.resume(1).unwrap() {
            SelectedMatchSpecDiagnosticNodeProgress::Ready {
                work_charged,
                source: _,
            } => assert_eq!(work_charged, 1),
            _ => panic!("the original root node must be retained in one charged step"),
        }
        assert!(matches!(
            cursor.resume(1),
            Err(SelectedMatchSpecDiagnosticNodeRejection::Terminal)
        ));
    }

    #[test]
    fn sparse_table_label_and_reverse_call_diagnostics_use_bounded_source() {
        use dreamvm_term::OwnedTermBoundedVisitEvent as Visit;

        // [{'$2147483647', [], [{'+', '$1', '$2'}]}]
        let events = [
            Visit::BeginCons,
            Visit::BeginTuple { arity: 3 },
            Visit::Atom(Atom::known("$2147483647")),
            Visit::Nil,
            Visit::BeginCons,
            Visit::BeginTuple { arity: 3 },
            Visit::Atom(Atom::known("+")),
            Visit::Atom(Atom::known("$1")),
            Visit::Atom(Atom::known("$2")),
            Visit::End,
            Visit::Nil,
            Visit::End,
            Visit::End,
            Visit::Nil,
            Visit::End,
        ];
        let mut index = SourceIndexBuilder::new();
        index
            .reserve(SelectedTraceMatchCompileCapacity {
                nodes: events.len(),
                edges: events.len(),
                frames: events.len(),
                ..Default::default()
            })
            .unwrap();
        for event in events {
            index.process(&event).unwrap();
        }
        let (clause, _) = index.two_children(index.root.unwrap()).unwrap();
        let mut lint = SelectedMatchSpecLintWorkspace::new(
            OwnedTerm::portable_nil(),
            SelectedMatchSpecLintDialect::Table,
        );
        lint.index = index;
        lint.tasks.push(LintTask::Clause(clause));
        while let Some(task) = lint.tasks.pop() {
            lint.step(task).unwrap();
        }
        assert_eq!(lint.bound_variables.len(), 1);
        assert_eq!(lint.bound_count, 1);
        assert!(lint.variable_is_bound(2_147_483_647));
        assert_eq!(
            lint.diagnostics
                .iter()
                .map(|diagnostic| diagnostic.number)
                .collect::<Vec<_>>(),
            [Some(2), Some(1)]
        );
        lint.bound_generation += 1;
        lint.bound_count = 0;
        assert!(!lint.variable_is_bound(2_147_483_647));
        lint.bind_variable(7).unwrap();
        assert_eq!(lint.bound_variables.len(), 2);
        for label in 0..=MAX_SELECTED_TRACE_VARIABLES {
            lint.bind_variable(label as u32).unwrap();
        }
        assert_eq!(lint.bound_count, MAX_SELECTED_TRACE_VARIABLES + 1);
    }

    #[test]
    fn flatmap_lint_skips_literal_keys_and_visits_values_in_reverse() {
        use dreamvm_term::OwnedTermBoundedVisitEvent as Visit;

        let events = [
            Visit::BeginMap { pair_count: 2 },
            Visit::Atom(Atom::known("$9")),
            Visit::Atom(Atom::known("$1")),
            Visit::Atom(Atom::known("key")),
            Visit::Atom(Atom::known("$2")),
            Visit::End,
        ];
        let mut index = SourceIndexBuilder::new();
        index
            .reserve(SelectedTraceMatchCompileCapacity {
                nodes: events.len(),
                edges: events.len(),
                frames: events.len(),
                ..Default::default()
            })
            .unwrap();
        for event in events {
            index.process(&event).unwrap();
        }
        let root = index.root.unwrap();
        let mut lint = SelectedMatchSpecLintWorkspace::new(
            OwnedTerm::portable_nil(),
            SelectedMatchSpecLintDialect::Table,
        );
        lint.index = index;
        lint.tasks.push(LintTask::Expression(
            root,
            SelectedTraceExpressionScope::Body,
        ));
        while let Some(task) = lint.tasks.pop() {
            lint.step(task).unwrap();
        }
        assert_eq!(
            lint.diagnostics
                .iter()
                .map(|diagnostic| diagnostic.number)
                .collect::<Vec<_>>(),
            [Some(2), Some(1)]
        );
    }

    #[test]
    fn nil_spec_is_outer_precheck_error_and_skips_compiler() {
        let mut lint = SelectedMatchSpecLintWorkspace::new(
            OwnedTerm::portable_nil(),
            SelectedMatchSpecLintDialect::Table,
        );
        loop {
            match lint.resume(1).unwrap() {
                SelectedMatchSpecLintProgress::NeedSourceBuild { .. } => {
                    panic!("this source does not trigger match-variable rewriting")
                }
                SelectedMatchSpecLintProgress::Rejected { failure } => {
                    panic!("unexpected source rejection: {failure:?}")
                }
                SelectedMatchSpecLintProgress::Pending { .. } => {}
                SelectedMatchSpecLintProgress::Ready { report, .. } => {
                    assert!(report.precheck_failed);
                    assert_eq!(report.diagnostics.len(), 1);
                    assert_eq!(
                        report.diagnostics[0].template,
                        "Match programs are not in a list."
                    );
                    break;
                }
                SelectedMatchSpecLintProgress::NeedCapacity { required, .. } => {
                    lint.reserve_capacity(required).unwrap();
                }
            }
        }
    }

    #[test]
    fn outer_proper_list_error_precedes_malformed_clause() {
        use dreamvm_term::OwnedTermBoundedVisitEvent as Visit;

        let events = [
            Visit::BeginCons,
            Visit::Atom(Atom::known("malformed_clause")),
            Visit::Atom(Atom::known("improper_tail")),
            Visit::End,
        ];
        let mut index = SourceIndexBuilder::new();
        index
            .reserve(SelectedTraceMatchCompileCapacity {
                nodes: events.len(),
                edges: events.len(),
                frames: events.len(),
                ..Default::default()
            })
            .unwrap();
        for event in events {
            index.process(&event).unwrap();
        }
        let mut lint = SelectedMatchSpecLintWorkspace::new(
            OwnedTerm::portable_nil(),
            SelectedMatchSpecLintDialect::Table,
        );
        lint.index = index;
        lint.phase = LintPhase::Prechecking;
        loop {
            match lint.resume(1).unwrap() {
                SelectedMatchSpecLintProgress::NeedSourceBuild { .. } => {
                    panic!("this source does not trigger match-variable rewriting")
                }
                SelectedMatchSpecLintProgress::Rejected { failure } => {
                    panic!("unexpected source rejection: {failure:?}")
                }
                SelectedMatchSpecLintProgress::Pending { .. } => {}
                SelectedMatchSpecLintProgress::Ready { report, .. } => {
                    assert_eq!(report.diagnostics.len(), 1);
                    assert_eq!(
                        report.diagnostics[0].template,
                        "Match programs are not in a proper list."
                    );
                    break;
                }
                SelectedMatchSpecLintProgress::NeedCapacity { required, .. } => {
                    lint.reserve_capacity(required).unwrap();
                }
            }
        }
    }
}

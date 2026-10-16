//! Selected trace match-spec compilation over one retained owned source.
//!
//! This module is deliberately separate from the legacy `Term` compiler. The
//! selected compiler consumes no process word and retains no Fragment locus.
//! Its program owns one immutable [`OwnedTerm`] source plus a qualified syntax
//! index whose node ordinals carry no storage authority.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_bif_traits::TraceMatchSpecTarget;
use dreamvm_term::{
    OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermNodeSource, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};

mod evaluate;
pub use evaluate::*;
mod program;
pub use program::*;
mod object_match;
pub use object_match::*;
mod opcodes;
pub use opcodes::*;
#[path = "selected_source_normalization.rs"]
mod selected_source_normalization;
use selected_source_normalization::{SourceNormalization, SourceNormalizationProgress};

// @generated-imports
use object_match::ets_exact_event_equal;
use opcodes::{SelectedTraceExpressionOpcode, SelectedTracePatternOpcode};
pub(crate) use opcodes::{
    selected_table_call_allowed, selected_trace_call_allowed_in_scope, selected_trace_call_opcode,
};
pub(crate) use program::{
    EventSlot, SourceIndexBuilder, SourceNodeId, SourceNodeKind, bounded_event_begins_node,
    parse_dollar_var, parse_ets_dollar_var,
};
use program::{SourceEdge, SourceNode, otp_map_key_is_variable, reserve_vec};

#[path = "selected_match_spec_test.rs"]
mod selected_match_spec_test;
pub use selected_match_spec_test::{
    SelectedMatchSpecTestFailure, SelectedMatchSpecTestProgress, SelectedMatchSpecTestWorkspace,
};

#[path = "selected_match_spec_lint.rs"]
mod selected_match_spec_lint;
pub use selected_match_spec_lint::{
    SelectedMatchSpecDiagnosticNodeCursor, SelectedMatchSpecDiagnosticNodeProgress,
    SelectedMatchSpecDiagnosticNodeRejection, SelectedMatchSpecLintDiagnostic,
    SelectedMatchSpecLintDialect, SelectedMatchSpecLintIndexedDiagnostics,
    SelectedMatchSpecLintProgress, SelectedMatchSpecLintReport, SelectedMatchSpecLintSeverity,
    SelectedMatchSpecLintWorkspace,
};

/// Maximum selected trace-pattern syntax nodes admitted by one program.
///
/// The bound is a correctness limit for the program index and every later
/// source-node cache. OTP independently reports system-limit for excessive
/// match-program compiler demand.
pub const MAX_SELECTED_TRACE_PATTERN_NODES: usize = 65_536;
const MAX_SELECTED_TRACE_VARIABLES: usize = 256;
static NEXT_SELECTED_TRACE_PROGRAM_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) static NEXT_SELECTED_TRACE_EVALUATION_ID: AtomicU64 = AtomicU64::new(1);

/// Exact host-only capacities required before a compile continuation re-enters
/// its source cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceMatchCompileCapacity {
    /// Owned-source traversal stack.
    pub cursor_work: usize,
    /// Qualified syntax nodes.
    pub nodes: usize,
    /// Direct-child index edges.
    pub edges: usize,
    /// Open source containers or chunked scalars.
    pub frames: usize,
    /// Pending validation tasks.
    pub validation_tasks: usize,
    /// Per-clause variable binding flags.
    pub variables: usize,
}

impl SelectedTraceMatchCompileCapacity {
    fn merge(self, other: Self) -> Self {
        Self {
            cursor_work: self.cursor_work.max(other.cursor_work),
            nodes: self.nodes.max(other.nodes),
            edges: self.edges.max(other.edges),
            frames: self.frames.max(other.frames),
            validation_tasks: self.validation_tasks.max(other.validation_tasks),
            variables: self.variables.max(other.variables),
        }
    }
}

/// Why one selected trace program could not compile.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceMatchCompileRejection {
    /// A continuation received no work budget.
    EmptyWorkBudget,
    /// Host-only scratch or program publication allocation failed.
    Storage,
    /// The immutable source failed its sealed semantic projection contract.
    SourceProjection,
    /// The source is not a legal trace match specification.
    Invalid(&'static str),
    /// The pattern exceeded the selected syntax-node correctness cap.
    SystemLimit,
    /// A completed or failed workspace was resumed.
    Terminal,
}

/// One compile rejection plus exact work already charged.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceMatchCompileFailure {
    /// Typed rejection.
    pub rejection: SelectedTraceMatchCompileRejection,
    /// Exact compile work charged before rejection.
    pub work_charged: usize,
}

/// Progress from one selected trace-program compile continuation.
#[doc(hidden)]
pub enum SelectedTraceMatchCompileProgress {
    /// More work remains with the unchanged source retained.
    Pending {
        /// Exact work charged in this continuation.
        work_charged: usize,
    },
    /// Host-only capacity must grow before the unchanged task resumes.
    NeedCapacity {
        /// Exact work charged before capacity was requested.
        work_charged: usize,
        /// Required total capacities.
        required: SelectedTraceMatchCompileCapacity,
    },
    /// Materialize the prepared normalized source under the original caller.
    NeedSourceBuild {
        /// Exact work charged before yielding the prepared build.
        work_charged: usize,
    },
    /// The complete program now owns the sole source backing.
    Ready {
        /// Exact work charged in this continuation.
        work_charged: usize,
        /// Published immutable selected trace program.
        program: Arc<SelectedTraceMatchProgram>,
    },
}

enum CompileState {
    Reading,
    Validating,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedTraceExpressionScope {
    Guard,
    Body,
}

// OTP guards recursive expression compilation with the scheduler stack limit.
// This selected compiler instead bounds expression descents, independently of
// syntax nodes and literal graphs. The numeric bound is a DREAM resource limit.
const MAX_SELECTED_EXPRESSION_DESCENTS: usize = 4096;

#[derive(Clone, Copy)]
enum ValidationTask {
    ClauseList(SourceNodeId),
    Clause(SourceNodeId),
    TraceHeadList(SourceNodeId),
    ReplaceBody {
        pattern: SourceNodeId,
        body: SourceNodeId,
    },
    ReplaceKeySeat {
        pattern_edge: u32,
        body_edge: u32,
        remaining: usize,
        constant: bool,
    },
    ReplaceKeyPair {
        pattern: SourceNodeId,
        body: SourceNodeId,
        constant: bool,
    },
    ReplaceKeyChildren {
        pattern_edge: Option<u32>,
        body_edge: Option<u32>,
        remaining: usize,
        constant: bool,
    },
    ReplaceKeyEvents {
        pattern: SourceNodeId,
        body: SourceNodeId,
        offset: usize,
    },
    ClauseExpressions {
        guards: SourceNodeId,
        body: SourceNodeId,
    },
    ClauseAfterPattern {
        pattern: SourceNodeId,
        guards: SourceNodeId,
        body: SourceNodeId,
    },
    Pattern {
        node: SourceNodeId,
        ground_map_key: bool,
    },
    PatternChildren {
        next: Option<u32>,
        remaining: usize,
        map_pairs: bool,
        ordinal: usize,
    },
    GuardList(SourceNodeId),
    BodyList {
        node: SourceNodeId,
        saw_expression: bool,
    },
    Literal(SourceNodeId),
    ExprMapChildren {
        next: Option<u32>,
        remaining: usize,
        key: bool,
        scope: SelectedTraceExpressionScope,
        depth: usize,
    },
    Expr {
        node: SourceNodeId,
        scope: SelectedTraceExpressionScope,
        depth: usize,
    },
    ExprChildren {
        next: Option<u32>,
        remaining: usize,
        scope: SelectedTraceExpressionScope,
        depth: usize,
    },
}

/// Source-conserving selected trace match-spec compiler.
#[doc(hidden)]
pub struct SelectedTraceMatchCompileWorkspace {
    target: TraceMatchSpecTarget,
    backtrace_depth: usize,
    ets_pattern: bool,
    ets_object: bool,
    ets_match_spec: bool,
    ets_replace_keypos: Option<usize>,
    ets_ordered_bounds: bool,
    ordered_bounds_next: Option<usize>,
    ets_events: Vec<OwnedTermBoundedVisitEvent>,
    ets_node_owners: Vec<Option<OwnedTermNodeSource>>,
    cursor: Option<OwnedTermVisitCursor>,
    cursor_ready: bool,
    event: EventSlot,
    builder: SourceIndexBuilder,
    validation: Vec<ValidationTask>,
    bound_variables: Vec<u32>,
    bound_generation: u32,
    variable_labels: Vec<u32>,
    ets_label_sort_next: Option<usize>,
    validation_started: bool,
    state: CompileState,
    failed_source: Option<OwnedTerm>,
    original_source: Option<OwnedTerm>,
    normalization: Option<SourceNormalization>,
    normalization_done: bool,
}

fn invalid(message: &'static str) -> SelectedTraceMatchCompileRejection {
    SelectedTraceMatchCompileRejection::Invalid(message)
}

pub(crate) fn source_edge(
    builder: &SourceIndexBuilder,
    id: u32,
) -> Result<&SourceEdge, SelectedTraceMatchCompileRejection> {
    builder
        .edge(id)
        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)
}

fn required_variable_capacity(
    builder: &SourceIndexBuilder,
    task: ValidationTask,
) -> Result<usize, SelectedTraceMatchCompileRejection> {
    let ValidationTask::Pattern { node, .. } = task else {
        return Ok(0);
    };
    let SelectedTracePatternOpcode::Bind(variable) = pattern_opcode_for(builder, node)? else {
        return Ok(0);
    };
    usize::try_from(variable)
        .ok()
        .and_then(|index| index.checked_add(1))
        .filter(|required| *required <= MAX_SELECTED_TRACE_VARIABLES)
        .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)
}

fn pattern_opcode_for(
    builder: &SourceIndexBuilder,
    node: SourceNodeId,
) -> Result<SelectedTracePatternOpcode, SelectedTraceMatchCompileRejection> {
    let source = builder
        .node(node)
        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
    Ok(match &source.kind {
        SourceNodeKind::Atom(atom) if atom.as_str() == "_" => SelectedTracePatternOpcode::Wildcard,
        SourceNodeKind::Atom(atom) => parse_dollar_var(atom.as_str())?
            .map(SelectedTracePatternOpcode::Bind)
            .unwrap_or(SelectedTracePatternOpcode::Literal),
        SourceNodeKind::Tuple { .. } => SelectedTracePatternOpcode::Tuple,
        SourceNodeKind::Cons => SelectedTracePatternOpcode::Cons,
        SourceNodeKind::Map { .. } => SelectedTracePatternOpcode::MapSubset,
        _ => SelectedTracePatternOpcode::Literal,
    })
}

fn ets_pattern_opcode_for(
    builder: &SourceIndexBuilder,
    node: SourceNodeId,
) -> Result<SelectedTracePatternOpcode, SelectedTraceMatchCompileRejection> {
    if let Some(SourceNode {
        kind: SourceNodeKind::Atom(atom),
        ..
    }) = builder.node(node)
        && atom.as_str() != "_"
    {
        return Ok(parse_ets_dollar_var(atom.as_str())?
            .map(SelectedTracePatternOpcode::Bind)
            .unwrap_or(SelectedTracePatternOpcode::Literal));
    }
    pattern_opcode_for(builder, node)
}

fn expression_opcode_for(
    builder: &SourceIndexBuilder,
    target: TraceMatchSpecTarget,
    ets_match_spec: bool,
    node: SourceNodeId,
) -> Result<SelectedTraceExpressionOpcode, SelectedTraceMatchCompileRejection> {
    let source = builder
        .node(node)
        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
    Ok(match &source.kind {
        SourceNodeKind::Atom(atom) if atom.as_str() == "$_" => {
            SelectedTraceExpressionOpcode::MatchedObject
        }
        SourceNodeKind::Atom(atom) if atom.as_str() == "$$" => {
            SelectedTraceExpressionOpcode::AllVariables
        }
        SourceNodeKind::Atom(atom) => (if ets_match_spec {
            parse_ets_dollar_var(atom.as_str())
        } else {
            parse_dollar_var(atom.as_str())
        })?
        .map(SelectedTraceExpressionOpcode::Variable)
        .unwrap_or(SelectedTraceExpressionOpcode::Literal),
        SourceNodeKind::Tuple { arity: 1 } => {
            let inner = source_edge(
                builder,
                source
                    .first_child
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
            )?;
            match &builder
                .node(inner.child)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .kind
            {
                SourceNodeKind::Atom(name) => {
                    let opcode = selected_trace_call_opcode(name.as_str(), 0, target)
                        .ok_or_else(|| invalid("unsupported trace match-spec expression"))?;
                    SelectedTraceExpressionOpcode::Call(opcode)
                }
                SourceNodeKind::Tuple { .. } => {
                    SelectedTraceExpressionOpcode::TupleConstructor { tuple: inner.child }
                }
                _ => {
                    return Err(invalid(
                        "expression tuple must be a call or double-wrapped tuple",
                    ));
                }
            }
        }
        SourceNodeKind::Tuple { arity } if *arity > 0 => {
            let operator = source_edge(
                builder,
                source
                    .first_child
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
            )?;
            let SourceNodeKind::Atom(name) = &builder
                .node(operator.child)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .kind
            else {
                return Err(invalid("expression call must start with an atom"));
            };
            let opcode = selected_trace_call_opcode(name.as_str(), arity - 1, target)
                .ok_or_else(|| invalid("unsupported trace match-spec expression"))?;
            SelectedTraceExpressionOpcode::Call(opcode)
        }
        SourceNodeKind::Tuple { .. } => {
            return Err(invalid(
                "expression tuple must be a call or double-wrapped tuple",
            ));
        }
        SourceNodeKind::Cons => SelectedTraceExpressionOpcode::Cons,
        SourceNodeKind::Map { .. } => SelectedTraceExpressionOpcode::MapConstructor,
        _ => SelectedTraceExpressionOpcode::Literal,
    })
}

fn install_validation_opcode(
    builder: &mut SourceIndexBuilder,
    bound_variables: &mut Vec<u32>,
    bound_generation: &mut u32,
    variable_labels: &[u32],
    target: TraceMatchSpecTarget,
    ets_match_spec: bool,
    task: ValidationTask,
) -> Result<(), SelectedTraceMatchCompileRejection> {
    match task {
        ValidationTask::Clause(_) => {
            *bound_generation = bound_generation
                .checked_add(1)
                .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
        }
        ValidationTask::Pattern { node, .. } => {
            let opcode = pattern_opcode_for(builder, node)?;
            let slot = &mut builder
                .nodes
                .get_mut(node.0 as usize)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .pattern_opcode;
            if slot.is_some_and(|installed| installed != opcode) {
                return Err(SelectedTraceMatchCompileRejection::SourceProjection);
            }
            *slot = Some(opcode);
            if let SelectedTracePatternOpcode::Bind(variable) = opcode {
                let index = usize::try_from(variable)
                    .map_err(|_| SelectedTraceMatchCompileRejection::SystemLimit)?;
                if bound_variables.len() <= index {
                    bound_variables.resize(index + 1, 0);
                }
                bound_variables[index] = *bound_generation;
            }
        }
        ValidationTask::Literal(node) => {
            let slot = &mut builder
                .nodes
                .get_mut(node.0 as usize)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .expression_opcode;
            if slot.is_some_and(|installed| installed != SelectedTraceExpressionOpcode::Literal) {
                return Err(SelectedTraceMatchCompileRejection::SourceProjection);
            }
            *slot = Some(SelectedTraceExpressionOpcode::Literal);
        }
        ValidationTask::Expr { node, scope, .. } => {
            let opcode = expression_opcode_for(builder, target, ets_match_spec, node)?;
            if let SelectedTraceExpressionOpcode::Call(call) = opcode
                && ((!selected_trace_call_allowed_in_scope(call, scope))
                    || (ets_match_spec && !selected_table_call_allowed(call)))
            {
                return Err(invalid("trace action found in match-spec guard"));
            }
            if let SelectedTraceExpressionOpcode::Variable(variable) = opcode {
                let index = variable_labels
                    .binary_search(&variable)
                    .map_err(|_| invalid("match-spec expression uses an unbound variable"))?;
                if bound_variables.get(index).copied() != Some(*bound_generation) {
                    return Err(invalid("match-spec expression uses an unbound variable"));
                }
            }
            let slot = &mut builder
                .nodes
                .get_mut(node.0 as usize)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .expression_opcode;
            if slot.is_some_and(|installed| installed != opcode) {
                return Err(SelectedTraceMatchCompileRejection::SourceProjection);
            }
            *slot = Some(opcode);
        }
        _ => {}
    }
    Ok(())
}

// erl_db_util.c db_match_keeps_key/db_match_eq_body: this is a syntax proof,
// not a comparison between one sampled input and its computed replacement.
fn replace_key_expansion(
    builder: &SourceIndexBuilder,
    events: &[OwnedTermBoundedVisitEvent],
    keypos: usize,
    task: ValidationTask,
) -> Result<[Option<ValidationTask>; 2], SelectedTraceMatchCompileRejection> {
    let projection = SelectedTraceMatchCompileRejection::SourceProjection;
    let node = |id| builder.node(id).ok_or(projection.clone());
    let atom = |id, expected: &str| {
        matches!(builder.node(id).map(|n| &n.kind),
            Some(SourceNodeKind::Atom(value)) if value.as_str() == expected)
    };
    let first = |id| node(id)?.first_child.ok_or(projection.clone());
    let edge = |id| builder.edge(id).ok_or(projection.clone());
    let rejected = || invalid("replacement match specification does not preserve the key");
    let one = |task| Ok([Some(task), None]);
    match task {
        ValidationTask::ReplaceBody { pattern, body } => {
            if keypos == 0 || !matches!(node(body)?.kind, SourceNodeKind::Cons) {
                return Err(rejected());
            }
            let (expression, tail) = builder.two_children(body)?;
            if !matches!(node(tail)?.kind, SourceNodeKind::Nil) {
                return Err(rejected());
            }
            if atom(expression, "$_") {
                return Ok([None, None]);
            }
            let (constructed, constant) = match node(expression)?.kind {
                SourceNodeKind::Tuple { arity: 1 } => (edge(first(expression)?)?.child, false),
                SourceNodeKind::Tuple { arity: 2 } => {
                    let (operator, value) = builder.two_children(expression)?;
                    if !atom(operator, "const") {
                        return Err(rejected());
                    }
                    (value, true)
                }
                _ => return Err(rejected()),
            };
            if !matches!(node(pattern)?.kind, SourceNodeKind::Tuple { arity } if arity >= keypos)
                || !matches!(node(constructed)?.kind, SourceNodeKind::Tuple { arity } if arity >= keypos)
            {
                return Err(rejected());
            }
            one(ValidationTask::ReplaceKeySeat {
                pattern_edge: first(pattern)?,
                body_edge: first(constructed)?,
                remaining: keypos,
                constant,
            })
        }
        ValidationTask::ReplaceKeySeat {
            pattern_edge,
            body_edge,
            remaining,
            constant,
        } => {
            let a = edge(pattern_edge)?;
            let b = edge(body_edge)?;
            if remaining > 1 {
                return one(ValidationTask::ReplaceKeySeat {
                    pattern_edge: a.next.ok_or(projection.clone())?,
                    body_edge: b.next.ok_or(projection.clone())?,
                    remaining: remaining - 1,
                    constant,
                });
            }
            if !constant && matches!(node(b.child)?.kind, SourceNodeKind::Tuple { arity: 3 }) {
                let (operator, position, object) = builder.three_children(b.child)?;
                if atom(operator, "element")
                    && atom(object, "$_")
                    && matches!(node(position)?.kind, SourceNodeKind::Small(value) if usize::try_from(value).ok() == Some(keypos))
                {
                    return Ok([None, None]);
                }
            }
            one(ValidationTask::ReplaceKeyPair {
                pattern: a.child,
                body: b.child,
                constant,
            })
        }
        ValidationTask::ReplaceKeyPair {
            pattern,
            body,
            constant,
        } => {
            let a = node(pattern)?;
            let mut body = body;
            let mut constant = constant;
            if !constant && matches!(node(body)?.kind, SourceNodeKind::Tuple { .. }) {
                match node(body)?.kind {
                    SourceNodeKind::Tuple { arity: 1 } => {
                        body = edge(first(body)?)?.child;
                        if !matches!(node(body)?.kind, SourceNodeKind::Tuple { .. }) {
                            return Err(rejected());
                        }
                    }
                    SourceNodeKind::Tuple { arity: 2 } => {
                        let (operator, value) = builder.two_children(body)?;
                        if !atom(operator, "const") {
                            return Err(rejected());
                        }
                        body = value;
                        constant = true;
                    }
                    _ => return Err(rejected()),
                }
            }
            let b = node(body)?;
            let count = match (&a.kind, &b.kind) {
                (SourceNodeKind::Tuple { arity: left }, SourceNodeKind::Tuple { arity: right })
                    if left == right =>
                {
                    Some(*left)
                }
                (SourceNodeKind::Cons, SourceNodeKind::Cons) => Some(2),
                (
                    _,
                    SourceNodeKind::Tuple { .. }
                    | SourceNodeKind::Cons
                    | SourceNodeKind::Map { .. },
                ) => return Err(rejected()),
                (SourceNodeKind::Atom(left), SourceNodeKind::Atom(right)) => {
                    if left != right
                        || matches!(left.as_str(), "_" | "$$" | "$_")
                        || (constant && parse_ets_dollar_var(left.as_str())?.is_some())
                    {
                        return Err(rejected());
                    }
                    return Ok([None, None]);
                }
                _ => None,
            };
            if let Some(remaining) = count {
                one(ValidationTask::ReplaceKeyChildren {
                    pattern_edge: a.first_child,
                    body_edge: b.first_child,
                    remaining,
                    constant,
                })
            } else {
                one(ValidationTask::ReplaceKeyEvents {
                    pattern,
                    body,
                    offset: 0,
                })
            }
        }
        ValidationTask::ReplaceKeyChildren {
            pattern_edge,
            body_edge,
            remaining,
            constant,
        } => {
            if remaining == 0 {
                return Ok([None, None]);
            }
            let a = edge(pattern_edge.ok_or(projection.clone())?)?;
            let b = edge(body_edge.ok_or(projection.clone())?)?;
            Ok([
                Some(ValidationTask::ReplaceKeyPair {
                    pattern: a.child,
                    body: b.child,
                    constant,
                }),
                Some(ValidationTask::ReplaceKeyChildren {
                    pattern_edge: a.next,
                    body_edge: b.next,
                    remaining: remaining - 1,
                    constant,
                }),
            ])
        }
        ValidationTask::ReplaceKeyEvents {
            pattern,
            body,
            offset,
        } => {
            let a = node(pattern)?;
            let b = node(body)?;
            let len = a
                .event_end
                .checked_sub(a.event_start)
                .ok_or(projection.clone())?;
            if len
                != b.event_end
                    .checked_sub(b.event_start)
                    .ok_or(projection.clone())?
            {
                return Err(rejected());
            }
            if offset == len {
                return Ok([None, None]);
            }
            let left = events
                .get(a.event_start + offset)
                .ok_or(projection.clone())?;
            let right = events
                .get(b.event_start + offset)
                .ok_or(projection.clone())?;
            // OTP boxed equality preserves signed-zero bits and local fun entry identity.
            let equal = match (left, right) {
                (OwnedTermBoundedVisitEvent::Float(a), OwnedTermBoundedVisitEvent::Float(b)) => {
                    a.to_bits() == b.to_bits()
                }
                (
                    OwnedTermBoundedVisitEvent::BeginFun(a),
                    OwnedTermBoundedVisitEvent::BeginFun(b),
                ) => a.new_uniq == b.new_uniq && ets_exact_event_equal(left, right),
                _ => ets_exact_event_equal(left, right),
            };
            if !equal {
                return Err(rejected());
            }
            one(ValidationTask::ReplaceKeyEvents {
                pattern,
                body,
                offset: offset + 1,
            })
        }
        _ => Err(projection.clone()),
    }
}

fn validation_expansion(
    builder: &SourceIndexBuilder,
    target: TraceMatchSpecTarget,
    ets_match_spec: bool,
    replace_keypos: Option<usize>,
    events: &[OwnedTermBoundedVisitEvent],
    task: ValidationTask,
) -> Result<[Option<ValidationTask>; 2], SelectedTraceMatchCompileRejection> {
    let none = [None, None];
    match task {
        ValidationTask::ClauseList(node) => match &builder
            .node(node)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
            .kind
        {
            SourceNodeKind::Nil => Ok(none),
            SourceNodeKind::Cons => {
                let (clause, tail) = builder.two_children(node)?;
                Ok([
                    Some(ValidationTask::Clause(clause)),
                    Some(ValidationTask::ClauseList(tail)),
                ])
            }
            _ => Err(invalid("match specification must be a proper list")),
        },
        ValidationTask::Clause(node) => {
            if !matches!(
                builder
                    .node(node)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                    .kind,
                SourceNodeKind::Tuple { arity: 3 }
            ) {
                return Err(invalid("match-spec clause must be a three-tuple"));
            }
            let (pattern, guards, body) = builder.three_children(node)?;
            if !ets_match_spec {
                let valid = match &builder
                    .node(pattern)
                    .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                    .kind
                {
                    SourceNodeKind::Tuple { .. } | SourceNodeKind::Cons | SourceNodeKind::Nil => {
                        true
                    }
                    SourceNodeKind::Atom(atom) => {
                        atom.as_str() == "_" || parse_ets_dollar_var(atom.as_str())?.is_some()
                    }
                    _ => false,
                };
                if !valid {
                    return Err(invalid("match head is invalid in trace context"));
                }
            }
            Ok([
                Some(ValidationTask::Pattern {
                    node: pattern,
                    ground_map_key: false,
                }),
                Some(ValidationTask::ClauseAfterPattern {
                    pattern,
                    guards,
                    body,
                }),
            ])
        }
        ValidationTask::TraceHeadList(node) => {
            match &builder
                .node(node)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .kind
            {
                SourceNodeKind::Nil => Ok(none),
                SourceNodeKind::Atom(atom) if atom.as_str() == "_" => Ok(none),
                SourceNodeKind::Cons => {
                    let (_, tail) = builder.two_children(node)?;
                    Ok([Some(ValidationTask::TraceHeadList(tail)), None])
                }
                _ => Err(invalid("trace head list must end in nil or underscore")),
            }
        }
        ValidationTask::ClauseAfterPattern {
            pattern,
            guards,
            body,
        } => {
            if replace_keypos.is_some() {
                Ok([
                    Some(ValidationTask::ReplaceBody { pattern, body }),
                    Some(ValidationTask::ClauseExpressions { guards, body }),
                ])
            } else {
                Ok([
                    Some(ValidationTask::ClauseExpressions { guards, body }),
                    (!ets_match_spec
                        && matches!(
                            builder
                                .node(pattern)
                                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                                .kind,
                            SourceNodeKind::Cons
                        ))
                    .then_some(ValidationTask::TraceHeadList(pattern)),
                ])
            }
        }
        ValidationTask::ReplaceBody { .. }
        | ValidationTask::ReplaceKeySeat { .. }
        | ValidationTask::ReplaceKeyPair { .. }
        | ValidationTask::ReplaceKeyChildren { .. }
        | ValidationTask::ReplaceKeyEvents { .. } => replace_key_expansion(
            builder,
            events,
            replace_keypos.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
            task,
        ),
        ValidationTask::ClauseExpressions { guards, body } => Ok([
            Some(ValidationTask::GuardList(guards)),
            Some(ValidationTask::BodyList {
                node: body,
                saw_expression: false,
            }),
        ]),
        ValidationTask::Pattern {
            node,
            ground_map_key,
        } => {
            let source = builder
                .node(node)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
            if ground_map_key {
                // `erl_db_util.c` emits one `matchKey` literal for the whole
                // source key. Only a top-level variable or underscore is
                // rejected; descendants are data, not pattern syntax.
                return match &source.kind {
                    SourceNodeKind::Atom(atom) if atom.as_str() == "_" => {
                        Err(invalid("underscore found in map key"))
                    }
                    SourceNodeKind::Atom(atom) if otp_map_key_is_variable(atom.as_str()) => {
                        Err(invalid("variable found in map key"))
                    }
                    _ => Ok(none),
                };
            }
            match &source.kind {
                SourceNodeKind::Tuple { arity } => Ok([
                    Some(ValidationTask::PatternChildren {
                        next: source.first_child,
                        remaining: *arity,
                        map_pairs: false,
                        ordinal: 0,
                    }),
                    None,
                ]),
                SourceNodeKind::Cons => Ok([
                    Some(ValidationTask::PatternChildren {
                        next: source.first_child,
                        remaining: 2,
                        map_pairs: false,
                        ordinal: 0,
                    }),
                    None,
                ]),
                SourceNodeKind::Map { pair_count } => Ok([
                    Some(ValidationTask::PatternChildren {
                        next: source.first_child,
                        remaining: pair_count
                            .checked_mul(2)
                            .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?,
                        map_pairs: true,
                        ordinal: 0,
                    }),
                    None,
                ]),
                _ => Ok(none),
            }
        }
        ValidationTask::PatternChildren {
            next,
            remaining,
            map_pairs,
            ordinal,
        } => {
            if remaining == 0 {
                return if next.is_none() {
                    Ok(none)
                } else {
                    Err(SelectedTraceMatchCompileRejection::SourceProjection)
                };
            }
            let edge = source_edge(
                builder,
                next.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
            )?;
            Ok([
                Some(ValidationTask::Pattern {
                    node: edge.child,
                    ground_map_key: map_pairs && ordinal % 2 == 0,
                }),
                Some(ValidationTask::PatternChildren {
                    next: edge.next,
                    remaining: remaining - 1,
                    map_pairs,
                    ordinal: ordinal + 1,
                }),
            ])
        }
        ValidationTask::GuardList(node) => match &builder
            .node(node)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
            .kind
        {
            SourceNodeKind::Nil => Ok(none),
            SourceNodeKind::Cons => {
                let (guard, tail) = builder.two_children(node)?;
                Ok([
                    Some(ValidationTask::Expr {
                        node: guard,
                        scope: SelectedTraceExpressionScope::Guard,
                        depth: 0,
                    }),
                    Some(ValidationTask::GuardList(tail)),
                ])
            }
            _ => Err(invalid("match-spec guards must be a proper list")),
        },
        ValidationTask::BodyList {
            node,
            saw_expression,
        } => match &builder
            .node(node)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
            .kind
        {
            SourceNodeKind::Nil => {
                if ets_match_spec && !saw_expression {
                    return Err(invalid("table match-spec body must return a value"));
                }
                Ok(none)
            }
            SourceNodeKind::Cons => {
                let (expression, tail) = builder.two_children(node)?;
                Ok([
                    Some(ValidationTask::Expr {
                        node: expression,
                        scope: SelectedTraceExpressionScope::Body,
                        depth: 0,
                    }),
                    Some(ValidationTask::BodyList {
                        node: tail,
                        saw_expression: true,
                    }),
                ])
            }
            _ => Err(invalid("match-spec body must be a proper list")),
        },
        ValidationTask::Expr { node, scope, depth } => {
            if depth > MAX_SELECTED_EXPRESSION_DESCENTS {
                return Err(SelectedTraceMatchCompileRejection::SystemLimit);
            }
            let source = builder
                .node(node)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
            match &source.kind {
                SourceNodeKind::Tuple { arity: 1 } => {
                    let inner_edge = source
                        .first_child
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                    let inner = source_edge(builder, inner_edge)?;
                    if inner.next.is_some() {
                        return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                    }
                    let inner_node = builder
                        .node(inner.child)
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                    match &inner_node.kind {
                        SourceNodeKind::Atom(name) => {
                            selected_trace_call_opcode(name.as_str(), 0, target).ok_or_else(
                                || invalid("unsupported trace match-spec expression"),
                            )?;
                            Ok(none)
                        }
                        SourceNodeKind::Tuple { arity } => Ok([
                            Some(ValidationTask::ExprChildren {
                                next: inner_node.first_child,
                                remaining: *arity,
                                scope,
                                depth,
                            }),
                            None,
                        ]),
                        _ => Err(invalid(
                            "expression tuple must be a call or double-wrapped tuple",
                        )),
                    }
                }
                SourceNodeKind::Tuple { arity } if *arity > 0 => {
                    let operator_edge = source
                        .first_child
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                    let operator = source_edge(builder, operator_edge)?;
                    let SourceNodeKind::Atom(operator_name) = &builder
                        .node(operator.child)
                        .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                        .kind
                    else {
                        return Err(invalid("expression call must start with an atom"));
                    };
                    let variable_operator = if ets_match_spec {
                        parse_ets_dollar_var(operator_name.as_str())?
                    } else {
                        parse_dollar_var(operator_name.as_str())?
                    };
                    if variable_operator.is_some() {
                        return Err(invalid("expression call cannot use a variable operator"));
                    }
                    let argument_count = arity - 1;
                    match selected_trace_call_opcode(operator_name.as_str(), argument_count, target)
                        .ok_or_else(|| invalid("unsupported trace match-spec expression"))?
                    {
                        SelectedTraceCallOpcode::Constant => Ok(none),
                        SelectedTraceCallOpcode::CurrentStacktrace if argument_count == 1 => {
                            let depth_edge = operator
                                .next
                                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
                            let depth = source_edge(builder, depth_edge)?;
                            if depth.next.is_some()
                                || !matches!(
                                    builder
                                        .node(depth.child)
                                        .ok_or(
                                            SelectedTraceMatchCompileRejection::SourceProjection,
                                        )?
                                        .kind,
                                    SourceNodeKind::Small(value) if value >= 0
                                )
                            {
                                return Err(invalid(
                                    "current_stacktrace depth must be a nonnegative small integer",
                                ));
                            }
                            Ok(none)
                        }
                        _ => Ok([
                            Some(ValidationTask::ExprChildren {
                                next: operator.next,
                                remaining: argument_count,
                                scope,
                                depth,
                            }),
                            None,
                        ]),
                    }
                }
                SourceNodeKind::Tuple { .. } => Err(invalid(
                    "expression tuple must be a call or double-wrapped tuple",
                )),
                SourceNodeKind::Cons => Ok([
                    Some(ValidationTask::ExprChildren {
                        next: source.first_child,
                        remaining: 2,
                        scope,
                        depth,
                    }),
                    None,
                ]),
                SourceNodeKind::Map { pair_count } => Ok([
                    Some(ValidationTask::ExprMapChildren {
                        next: source.first_child,
                        remaining: pair_count
                            .checked_mul(2)
                            .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?,
                        key: true,
                        scope,
                        depth,
                    }),
                    None,
                ]),
                _ => Ok(none),
            }
        }
        ValidationTask::Literal(_) => Ok(none),
        ValidationTask::ExprMapChildren {
            next,
            remaining,
            key,
            scope,
            depth,
        } => {
            if remaining == 0 {
                return if next.is_none() {
                    Ok(none)
                } else {
                    Err(SelectedTraceMatchCompileRejection::SourceProjection)
                };
            }
            let edge = source_edge(
                builder,
                next.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
            )?;
            Ok([
                Some(if key {
                    ValidationTask::Literal(edge.child)
                } else {
                    ValidationTask::Expr {
                        node: edge.child,
                        scope,
                        depth: depth + 1,
                    }
                }),
                Some(ValidationTask::ExprMapChildren {
                    next: edge.next,
                    remaining: remaining - 1,
                    key: !key,
                    scope,
                    depth,
                }),
            ])
        }
        ValidationTask::ExprChildren {
            next,
            remaining,
            scope,
            depth,
        } => {
            if remaining == 0 {
                return if next.is_none() {
                    Ok(none)
                } else {
                    Err(SelectedTraceMatchCompileRejection::SourceProjection)
                };
            }
            let edge = source_edge(
                builder,
                next.ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?,
            )?;
            Ok([
                Some(ValidationTask::Expr {
                    node: edge.child,
                    scope,
                    depth: depth + 1,
                }),
                Some(ValidationTask::ExprChildren {
                    next: edge.next,
                    remaining: remaining - 1,
                    scope,
                    depth,
                }),
            ])
        }
    }
}

impl SelectedTraceMatchCompileWorkspace {
    /// Start one selected trace compile without projecting its source.
    #[must_use]
    pub fn new(source: OwnedTerm, target: TraceMatchSpecTarget) -> Self {
        Self {
            target,
            backtrace_depth: 8,
            ets_pattern: false,
            ets_object: false,
            ets_match_spec: false,
            ets_replace_keypos: None,
            ets_ordered_bounds: false,
            ordered_bounds_next: None,
            ets_events: Vec::new(),
            ets_node_owners: Vec::new(),
            cursor: Some(OwnedTermVisitCursor::new(source)),
            cursor_ready: false,
            event: EventSlot(None, None, false),
            builder: SourceIndexBuilder::new(),
            validation: Vec::new(),
            bound_variables: Vec::new(),
            bound_generation: 0,
            variable_labels: Vec::new(),
            ets_label_sort_next: None,
            validation_started: false,
            state: CompileState::Reading,
            failed_source: None,
            original_source: None,
            normalization: None,
            normalization_done: false,
        }
    }

    /// Start one trace compile with the calling VM's current backtrace depth.
    /// The immutable program retains this value across all compile retries and
    /// later VM flag changes; it is not a term graph limit.
    #[must_use]
    pub fn with_backtrace_depth(
        source: OwnedTerm,
        target: TraceMatchSpecTarget,
        depth: usize,
    ) -> Self {
        let mut workspace = Self::new(source, target);
        workspace.backtrace_depth = depth;
        workspace
    }

    pub(super) fn retain_original_source(&mut self, source: Option<OwnedTerm>) {
        self.normalization_done = source.is_some();
        self.original_source = source;
    }

    /// Whether the original execution-source build needs materialization.
    #[doc(hidden)]
    pub fn source_build_pending(&self) -> bool {
        self.normalization
            .as_ref()
            .is_some_and(SourceNormalization::build_pending)
    }

    /// Withdraw the exact prepared normalization build, if one is ready.
    #[doc(hidden)]
    pub fn take_source_build(&mut self) -> Option<dreamvm_term::PreparedTermBuildPlan> {
        self.normalization.as_mut()?.take_build()
    }

    /// Restore a refused source build without replaying its projection.
    ///
    /// # Errors
    /// Rejects a build outside its original pending normalization stage.
    #[doc(hidden)]
    pub fn restore_source_build(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.normalization
            .as_mut()
            .ok_or(SelectedTraceMatchCompileRejection::Terminal)?
            .restore_build(plan)
    }

    /// Resume validation against the admitted canonical execution source.
    ///
    /// # Errors
    /// Rejects completion outside the original taken-build stage.
    #[doc(hidden)]
    pub fn finish_source_build(
        &mut self,
        source: OwnedTerm,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        let normalized = self
            .normalization
            .take()
            .ok_or(SelectedTraceMatchCompileRejection::Terminal)?
            .finish(source)?;
        self.original_source = Some(normalized.original);
        self.normalization_done = true;
        self.cursor = Some(OwnedTermVisitCursor::new(normalized.source));
        self.cursor_ready = false;
        self.event.0 = None;
        self.event.1 = None;
        self.builder.reset();
        self.validation.clear();
        self.bound_variables.clear();
        self.bound_generation = 0;
        self.variable_labels.clear();
        self.ets_label_sort_next = None;
        self.ordered_bounds_next = None;
        self.validation_started = false;
        self.ets_events.clear();
        self.ets_node_owners.clear();
        self.state = CompileState::Reading;
        Ok(())
    }

    /// Compile one ETS object pattern with the same bounded structural
    /// validator used for match-specification heads. No guard or body syntax
    /// is admitted on this route.
    #[must_use]
    pub fn new_ets_pattern(source: OwnedTerm) -> Self {
        let mut workspace = Self::new(source, TraceMatchSpecTarget::Call);
        workspace.ets_pattern = true;
        workspace
    }

    /// Compile the table match-specification dialect through the same recipe
    /// compiler. Table expressions exclude trace actions and require a result.
    #[must_use]
    pub fn new_ets_match_spec(source: OwnedTerm) -> Self {
        let mut workspace = Self::new(source, TraceMatchSpecTarget::Call);
        workspace.ets_match_spec = true;
        workspace
    }

    /// Compile the table dialect with bounded ordered-key metadata.
    /// Variable and map presence follows OTP's `key_boundness` analysis;
    /// each source node propagates its flags once after syntax validation.
    #[must_use]
    pub fn new_ets_ordered_match_spec(source: OwnedTerm) -> Self {
        let mut workspace = Self::new_ets_match_spec(source);
        workspace.ets_ordered_bounds = true;
        workspace
    }

    /// Compile replacement clauses with OTP's syntactic key-preservation proof.
    /// Each syntax edge or literal token consumes one compiler step.
    #[must_use]
    pub fn new_ets_replace_match_spec(source: OwnedTerm, keypos: usize) -> Self {
        let mut workspace = Self::new_ets_match_spec(source);
        workspace.ets_replace_keypos = Some(keypos);
        workspace
    }

    /// Index one exact ETS snapshot object under the same bounded owner
    /// visitor. Object atoms remain data and are never parsed as variables.
    #[must_use]
    pub fn new_ets_object(source: OwnedTerm) -> Self {
        let mut workspace = Self::new(source, TraceMatchSpecTarget::Call);
        workspace.ets_object = true;
        workspace.event.2 = true;
        workspace
    }

    /// Reserve every requested host-only capacity between source reads.
    ///
    /// # Errors
    ///
    /// Reports storage refusal or a terminal workspace or source cursor.
    /// Shrinking source-cursor capacity is also rejected as terminal.
    pub fn reserve_capacity(
        &mut self,
        required: SelectedTraceMatchCompileCapacity,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        if matches!(self.state, CompileState::Terminal) {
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
        self.builder.reserve(required)?;
        reserve_vec(&mut self.validation, required.validation_tasks)?;
        reserve_vec(&mut self.variable_labels, required.variables)?;
        reserve_vec(&mut self.bound_variables, required.variables)
    }

    /// Whether a completed ETS object compiler can start another object.
    ///
    /// The completed object program may still be in use by its matcher. The
    /// caller must first consume that matcher with
    /// [`Self::recycle_completed_ets_object`] before preparing another source.
    #[doc(hidden)]
    #[must_use]
    pub fn is_completed_ets_object(&self) -> bool {
        self.ets_object
            && matches!(self.state, CompileState::Terminal)
            && self.cursor.is_none()
            && self.failed_source.is_none()
    }

    /// Reclaim a completed candidate's index storage after its matcher is done.
    ///
    /// Binding owners have already been detached from the object program when
    /// the caller reaches this boundary. A shared program is simply dropped;
    /// no storage is mutated while another program borrower remains.
    #[doc(hidden)]
    pub fn recycle_completed_ets_object(
        &mut self,
        matcher: SelectedEtsPatternMatchWorkspace,
    ) -> bool {
        if !self.is_completed_ets_object() || !matcher.terminal || !matcher.object.ets_object {
            return false;
        }

        let SelectedEtsPatternMatchWorkspace {
            pattern: _,
            object,
            tasks: _,
            bindings: _,
            started: _,
            terminal: _,
            matched: _,
        } = matcher;
        let Ok(mut object) = Arc::try_unwrap(object) else {
            return false;
        };
        if object.ets_events.is_none() {
            return false;
        }

        self.builder.nodes = core::mem::take(&mut object.nodes);
        self.builder.nodes.clear();
        self.builder.edges = core::mem::take(&mut object.edges);
        self.builder.edges.clear();
        self.builder.root = None;
        self.builder.event_index = 0;
        self.builder.frames.clear();

        self.ets_events = object.ets_events.take().expect("checked object events");
        self.ets_events.clear();
        self.ets_node_owners = core::mem::take(&mut object.ets_node_owners);
        self.ets_node_owners.clear();
        self.validation.clear();
        self.bound_variables.clear();
        self.bound_generation = 0;
        self.variable_labels.clear();
        self.ets_label_sort_next = None;
        self.ordered_bounds_next = None;
        self.validation_started = false;
        self.event.0 = None;
        self.event.1 = None;
        true
    }

    /// Start the next detached ETS candidate with this workspace's retained
    /// index allocations.
    ///
    /// # Errors
    ///
    /// Returns `SelectedTraceMatchCompileRejection::Terminal` unless this
    /// workspace has completed an ETS object.
    #[doc(hidden)]
    pub fn prepare_next_ets_object(
        &mut self,
        source: OwnedTerm,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        if !self.is_completed_ets_object() {
            return Err(SelectedTraceMatchCompileRejection::Terminal);
        }

        self.builder.nodes.clear();
        self.builder.edges.clear();
        self.builder.frames.clear();
        self.builder.root = None;
        self.builder.event_index = 0;
        self.ets_events.clear();
        self.ets_node_owners.clear();
        self.validation.clear();
        self.bound_variables.clear();
        self.bound_generation = 0;
        self.variable_labels.clear();
        self.ets_label_sort_next = None;
        self.ordered_bounds_next = None;
        self.validation_started = false;
        self.cursor = Some(OwnedTermVisitCursor::new(source));
        self.cursor_ready = false;
        self.event.0 = None;
        self.event.1 = None;
        self.failed_source = None;
        self.state = CompileState::Reading;
        Ok(())
    }

    /// Recover the exact source after a compile rejection.
    ///
    /// Successful publication moves the source into the returned program and
    /// therefore makes this method return `None`.
    #[must_use]
    pub fn recover_failed_source(mut self) -> Option<OwnedTerm> {
        self.failed_source
            .take()
            .or_else(|| self.cursor.take().map(OwnedTermVisitCursor::into_source))
            .or_else(|| {
                self.normalization
                    .as_ref()
                    .map(SourceNormalization::original)
            })
    }

    fn fail(
        &mut self,
        rejection: SelectedTraceMatchCompileRejection,
        work_charged: usize,
    ) -> SelectedTraceMatchCompileFailure {
        if self.failed_source.is_none() {
            self.failed_source = self
                .cursor
                .take()
                .map(OwnedTermVisitCursor::into_source)
                .or_else(|| {
                    self.normalization
                        .as_ref()
                        .map(SourceNormalization::original)
                });
        }
        self.state = CompileState::Terminal;
        SelectedTraceMatchCompileFailure {
            rejection,
            work_charged,
        }
    }

    fn cursor_rejection<Error>(
        rejection: OwnedTermVisitCursorRejection<Error>,
    ) -> SelectedTraceMatchCompileRejection {
        match rejection {
            OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                SelectedTraceMatchCompileRejection::EmptyWorkBudget
            }
            OwnedTermVisitCursorRejection::Storage => SelectedTraceMatchCompileRejection::Storage,
            OwnedTermVisitCursorRejection::Projection
            | OwnedTermVisitCursorRejection::Resource
            | OwnedTermVisitCursorRejection::PrivateTerm
            | OwnedTermVisitCursorRejection::MagicReferenceSave(_)
            | OwnedTermVisitCursorRejection::Visitor(_) => {
                SelectedTraceMatchCompileRejection::SourceProjection
            }
            OwnedTermVisitCursorRejection::Terminal => SelectedTraceMatchCompileRejection::Terminal,
        }
    }

    /// Resume compilation under a positive deterministic work budget.
    ///
    /// # Errors
    ///
    /// Reports an empty budget, terminal workspace, storage or source
    /// projection failure, invalid syntax, or the syntax-node limit, with
    /// the work already charged.
    ///
    /// # Panics
    ///
    /// Panics if the validation state loses its retained source cursor,
    /// violating the compiler's internal state invariant.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<SelectedTraceMatchCompileProgress, SelectedTraceMatchCompileFailure> {
        if work_budget == 0 {
            return Err(self.fail(SelectedTraceMatchCompileRejection::EmptyWorkBudget, 0));
        }
        if matches!(self.state, CompileState::Terminal) {
            return Err(SelectedTraceMatchCompileFailure {
                rejection: SelectedTraceMatchCompileRejection::Terminal,
                work_charged: 0,
            });
        }
        let mut work_charged = 0;
        while work_charged < work_budget {
            if let Some(normalization) = self.normalization.as_mut() {
                return match normalization.resume(&self.builder, work_budget - work_charged) {
                    Ok(SourceNormalizationProgress::Pending { work_charged: work }) => {
                        Ok(SelectedTraceMatchCompileProgress::Pending {
                            work_charged: work_charged + work,
                        })
                    }
                    Ok(SourceNormalizationProgress::NeedBuild { work_charged: work }) => {
                        Ok(SelectedTraceMatchCompileProgress::NeedSourceBuild {
                            work_charged: work_charged + work,
                        })
                    }
                    Err(failure) => {
                        Err(self.fail(failure.rejection, work_charged + failure.work_charged))
                    }
                };
            }
            match self.state {
                CompileState::Reading => {
                    if let Some(event) = self.event.0.take() {
                        let required = self.builder.required_for(&event);
                        if !self.builder.has_capacity(required) {
                            self.event.0 = Some(event);
                            return Ok(SelectedTraceMatchCompileProgress::NeedCapacity {
                                work_charged,
                                required,
                            });
                        }
                        if (self.ets_pattern
                            || self.ets_object
                            || self.ets_replace_keypos.is_some())
                            && self.ets_events.try_reserve(1).is_err()
                        {
                            self.event.0 = Some(event);
                            return Err(self
                                .fail(SelectedTraceMatchCompileRejection::Storage, work_charged));
                        }
                        let old_node_count = self.builder.nodes.len();
                        if self.ets_object && self.ets_node_owners.try_reserve(1).is_err() {
                            self.event.0 = Some(event);
                            return Err(self
                                .fail(SelectedTraceMatchCompileRejection::Storage, work_charged));
                        }
                        if let Err(rejection) = self.builder.process(&event) {
                            return Err(self.fail(rejection, work_charged + 1));
                        }
                        if self.ets_object && self.builder.nodes.len() != old_node_count {
                            self.ets_node_owners.push(self.event.1.take());
                        } else {
                            self.event.1 = None;
                        }
                        if self.ets_pattern || self.ets_object || self.ets_replace_keypos.is_some()
                        {
                            self.ets_events.push(event);
                        }
                        work_charged += 1;
                        if self.cursor_ready {
                            self.state = CompileState::Validating;
                        }
                        continue;
                    }
                    let Some(cursor) = self.cursor.as_mut() else {
                        return Err(self.fail(
                            SelectedTraceMatchCompileRejection::SourceProjection,
                            work_charged,
                        ));
                    };
                    match cursor.resume(&mut self.event, 1) {
                        Ok(OwnedTermVisitCursorProgress::Pending {
                            work_charged: cursor_work,
                        }) => {
                            work_charged += cursor_work;
                        }
                        Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                            work_charged: cursor_work,
                            required,
                        }) => {
                            work_charged += cursor_work;
                            return Ok(SelectedTraceMatchCompileProgress::NeedCapacity {
                                work_charged,
                                required: self.builder.capacity().merge(
                                    SelectedTraceMatchCompileCapacity {
                                        cursor_work: required,
                                        ..Default::default()
                                    },
                                ),
                            });
                        }
                        Ok(OwnedTermVisitCursorProgress::Ready {
                            work_charged: cursor_work,
                        }) => {
                            work_charged += cursor_work;
                            self.cursor_ready = true;
                            if self.event.0.is_none() {
                                self.state = CompileState::Validating;
                            }
                        }
                        Err(failure) => {
                            let charged = work_charged + failure.work_charged;
                            let rejection = Self::cursor_rejection(failure.rejection);
                            return Err(self.fail(rejection, charged));
                        }
                    }
                }
                CompileState::Validating => {
                    if let Some(index) = self.ets_label_sort_next {
                        if index > 0
                            && self.variable_labels[index - 1] > self.variable_labels[index]
                        {
                            self.variable_labels.swap(index - 1, index);
                            self.bound_variables.swap(index - 1, index);
                            self.ets_label_sort_next = Some(index - 1);
                        } else {
                            self.ets_label_sort_next = None;
                        }
                        work_charged += 1;
                        continue;
                    }
                    if self.event.0.is_some() || !self.builder.frames.is_empty() {
                        return Err(self.fail(
                            SelectedTraceMatchCompileRejection::SourceProjection,
                            work_charged,
                        ));
                    }
                    let Some(root) = self.builder.root else {
                        return Err(self.fail(
                            SelectedTraceMatchCompileRejection::SourceProjection,
                            work_charged,
                        ));
                    };
                    if !self.validation_started && !self.ets_object {
                        if self.validation.capacity() < 1 {
                            return Ok(SelectedTraceMatchCompileProgress::NeedCapacity {
                                work_charged,
                                required: self.builder.capacity().merge(
                                    SelectedTraceMatchCompileCapacity {
                                        validation_tasks: 1,
                                        ..Default::default()
                                    },
                                ),
                            });
                        }
                        self.validation.push(if self.ets_pattern {
                            ValidationTask::Pattern {
                                node: root,
                                ground_map_key: false,
                            }
                        } else {
                            ValidationTask::ClauseList(root)
                        });
                        self.validation_started = true;
                    }
                    if let Some(task) = self.validation.pop() {
                        if !self.normalization_done
                            && let ValidationTask::Pattern {
                                node,
                                ground_map_key: false,
                            } = task
                            && let Some(SourceNode {
                                kind: SourceNodeKind::Atom(atom),
                                ..
                            }) = self.builder.node(node)
                            && parse_ets_dollar_var(atom.as_str())
                                .map_err(|rejection| self.fail(rejection, work_charged))?
                                .is_some_and(|label| label >= 25)
                        {
                            let source = self
                                .cursor
                                .take()
                                .expect("validated source cursor")
                                .into_source();
                            self.normalization = Some(SourceNormalization::new(source));
                            work_charged += 1;
                            continue;
                        }
                        let expansion = match validation_expansion(
                            &self.builder,
                            self.target,
                            self.ets_match_spec,
                            self.ets_replace_keypos,
                            &self.ets_events,
                            task,
                        ) {
                            Ok(expansion) => expansion,
                            Err(rejection) => {
                                return Err(self.fail(rejection, work_charged + 1));
                            }
                        };
                        let additional = expansion.iter().filter(|task| task.is_some()).count();
                        let required_tasks = self.validation.len().saturating_add(additional);
                        let sparse_opcode = if !self.ets_object {
                            if let ValidationTask::Pattern { node, .. } = task {
                                match ets_pattern_opcode_for(&self.builder, node) {
                                    Ok(opcode) => Some((node, opcode)),
                                    Err(rejection) => {
                                        return Err(self.fail(rejection, work_charged + 1));
                                    }
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let sparse_required = sparse_opcode.map(|(_, opcode)| {
                            self.variable_labels.len()
                                + usize::from(matches!(opcode,
                                SelectedTracePatternOpcode::Bind(label)
                                    if self.variable_labels.binary_search(&label).is_err()))
                        });
                        let required_variables = match sparse_required
                            .map(Ok)
                            .unwrap_or_else(|| required_variable_capacity(&self.builder, task))
                        {
                            Ok(required) => required,
                            Err(rejection) => {
                                return Err(self.fail(rejection, work_charged + 1));
                            }
                        };
                        if !self.ets_pattern
                            && !self.ets_match_spec
                            && required_variables > MAX_SELECTED_TRACE_VARIABLES
                        {
                            return Err(self.fail(
                                SelectedTraceMatchCompileRejection::SystemLimit,
                                work_charged + 1,
                            ));
                        }
                        if self.validation.capacity() < required_tasks
                            || self.bound_variables.capacity() < required_variables
                            || self.variable_labels.capacity() < required_variables
                        {
                            self.validation.push(task);
                            return Ok(SelectedTraceMatchCompileProgress::NeedCapacity {
                                work_charged,
                                required: self.builder.capacity().merge(
                                    SelectedTraceMatchCompileCapacity {
                                        validation_tasks: required_tasks,
                                        variables: required_variables,
                                        ..Default::default()
                                    },
                                ),
                            });
                        }
                        if let Some((node, opcode)) = sparse_opcode {
                            self.builder.nodes[node.0 as usize].pattern_opcode = Some(opcode);
                            if let SelectedTracePatternOpcode::Bind(label) = opcode {
                                match self.variable_labels.binary_search(&label) {
                                    Ok(index) => {
                                        self.bound_variables[index] = self.bound_generation
                                    }
                                    Err(_) => {
                                        self.variable_labels.push(label);
                                        self.ets_label_sort_next =
                                            Some(self.variable_labels.len() - 1);
                                        self.bound_variables.push(self.bound_generation);
                                    }
                                }
                            }
                        } else if let Err(rejection) = install_validation_opcode(
                            &mut self.builder,
                            &mut self.bound_variables,
                            &mut self.bound_generation,
                            &self.variable_labels,
                            self.target,
                            self.ets_match_spec,
                            task,
                        ) {
                            return Err(self.fail(rejection, work_charged + 1));
                        }
                        if let Some(second) = expansion[1] {
                            self.validation.push(second);
                        }
                        if let Some(first) = expansion[0] {
                            self.validation.push(first);
                        }
                        work_charged += 1;
                        continue;
                    }
                    if self.ets_ordered_bounds {
                        let next = *self
                            .ordered_bounds_next
                            .get_or_insert(self.builder.nodes.len());
                        if next > 0 {
                            let ordinal = next - 1;
                            let node = &self.builder.nodes[ordinal];
                            let variable = match &node.kind {
                                SourceNodeKind::Atom(atom) => {
                                    atom.as_str() == "_"
                                        || parse_ets_dollar_var(atom.as_str())
                                            .ok()
                                            .flatten()
                                            .is_some()
                                }
                                _ => false,
                            };
                            let has_variable = node.ordered_variable || variable;
                            let has_map =
                                node.ordered_map || matches!(node.kind, SourceNodeKind::Map { .. });
                            let parent = node.parent;
                            self.builder.nodes[ordinal].ordered_variable = has_variable;
                            self.builder.nodes[ordinal].ordered_map = has_map;
                            if let Some(parent) = parent {
                                if parent.0 as usize >= ordinal {
                                    return Err(self.fail(
                                        SelectedTraceMatchCompileRejection::SourceProjection,
                                        work_charged + 1,
                                    ));
                                }
                                let parent = &mut self.builder.nodes[parent.0 as usize];
                                parent.ordered_variable |= has_variable;
                                parent.ordered_map |= has_map;
                            }
                            *self
                                .ordered_bounds_next
                                .as_mut()
                                .expect("admitted metadata cursor") = ordinal;
                            work_charged += 1;
                            continue;
                        }
                    }
                    let source = self
                        .cursor
                        .take()
                        .expect("validation retains one source cursor")
                        .into_source();
                    let nodes = std::mem::take(&mut self.builder.nodes);
                    let edges = std::mem::take(&mut self.builder.edges);
                    let program = Arc::new(SelectedTraceMatchProgram {
                        identity: NEXT_SELECTED_TRACE_PROGRAM_ID.fetch_add(1, Ordering::Relaxed),
                        source,
                        original_source: self.original_source.take(),
                        target: self.target,
                        backtrace_depth: self.backtrace_depth,
                        nodes,
                        edges,
                        root,
                        variable_slots: self.bound_variables.len(),
                        variable_labels: core::mem::take(&mut self.variable_labels),
                        ets_pattern: self.ets_pattern,
                        ets_object: self.ets_object,
                        ets_match_spec: self.ets_match_spec,
                        ets_replace_keypos: self.ets_replace_keypos,
                        ets_ordered_bounds: self.ets_ordered_bounds,
                        ets_node_owners: core::mem::take(&mut self.ets_node_owners),
                        ets_events: (self.ets_pattern || self.ets_object)
                            .then(|| core::mem::take(&mut self.ets_events)),
                    });
                    self.state = CompileState::Terminal;
                    return Ok(SelectedTraceMatchCompileProgress::Ready {
                        work_charged,
                        program,
                    });
                }
                CompileState::Terminal => unreachable!(),
            }
        }
        Ok(SelectedTraceMatchCompileProgress::Pending { work_charged })
    }
}

#[cfg(test)]
mod tests;

//! Selected trace evaluation: the semantic request and reply protocol and the resumable evaluation workspace.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use dreamvm_term::OwnedTerm;

// @generated-imports
use super::NEXT_SELECTED_TRACE_EVALUATION_ID;
use super::opcodes::{
    SelectedTraceCallOpcode, SelectedTraceExpressionOpcode, SelectedTracePatternOpcode,
};
use super::program::{
    SelectedTraceBodyOutcome, SelectedTraceInputPathId, SelectedTraceInputPathStep,
    SelectedTraceInputRole, SelectedTraceMatchProgram, SelectedTraceProgramLiteralCursor,
    SelectedTraceProgramLiteralRejection, SelectedTraceProgramNode, SelectedTraceProgramNodeShape,
    SelectedTraceValueRecipeId, SelectedTraceValueShape, SourceEdge, SourceNode, SourceNodeId,
    SourceNodeKind,
};
/// One lexical semantic request over evaluator-owned path and recipe IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceSemanticOperation {
    Describe {
        input: SelectedTraceInputPathId,
    },
    ExactInputLiteral {
        input: SelectedTraceInputPathId,
        literal: SelectedTraceProgramNode,
    },
    ExactInputs {
        left: SelectedTraceInputPathId,
        right: SelectedTraceInputPathId,
    },
    MapLookup {
        map: SelectedTraceInputPathId,
        key: SelectedTraceProgramNode,
    },
    EvaluateGuard {
        recipe: SelectedTraceValueRecipeId,
    },
    EvaluateBody {
        recipe: SelectedTraceValueRecipeId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedTraceSemanticReplyKind {
    Shape,
    Boolean,
    Body,
    Rejected,
}

fn expected_reply_kind(
    operation: SelectedTraceSemanticOperation,
) -> SelectedTraceSemanticReplyKind {
    match operation {
        SelectedTraceSemanticOperation::Describe { .. } => SelectedTraceSemanticReplyKind::Shape,
        SelectedTraceSemanticOperation::ExactInputLiteral { .. }
        | SelectedTraceSemanticOperation::ExactInputs { .. }
        | SelectedTraceSemanticOperation::MapLookup { .. }
        | SelectedTraceSemanticOperation::EvaluateGuard { .. } => {
            SelectedTraceSemanticReplyKind::Boolean
        }
        SelectedTraceSemanticOperation::EvaluateBody { .. } => SelectedTraceSemanticReplyKind::Body,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectedTraceSemanticGeneration {
    evaluation: u64,
    request: u64,
}

/// Move-only request token. Consuming it is the only way to mint a matching
/// reply generation.
#[doc(hidden)]
pub struct SelectedTraceSemanticRequest {
    generation: SelectedTraceSemanticGeneration,
    operation: SelectedTraceSemanticOperation,
}

impl SelectedTraceSemanticRequest {
    #[must_use]
    pub const fn operation(&self) -> SelectedTraceSemanticOperation {
        self.operation
    }

    #[must_use]
    pub fn reply_shape(self, shape: SelectedTraceValueShape) -> SelectedTraceSemanticReply {
        SelectedTraceSemanticReply {
            generation: self.generation,
            value: SelectedTraceSemanticReplyValue::Shape(shape),
        }
    }

    #[must_use]
    pub const fn reply_boolean(self, value: bool) -> SelectedTraceSemanticReply {
        SelectedTraceSemanticReply {
            generation: self.generation,
            value: SelectedTraceSemanticReplyValue::Boolean(value),
        }
    }

    #[must_use]
    pub fn reply_body(self, outcome: SelectedTraceBodyOutcome) -> SelectedTraceSemanticReply {
        SelectedTraceSemanticReply {
            generation: self.generation,
            value: SelectedTraceSemanticReplyValue::Body(outcome),
        }
    }

    #[must_use]
    pub const fn reply_rejected(self) -> SelectedTraceSemanticReply {
        SelectedTraceSemanticReply {
            generation: self.generation,
            value: SelectedTraceSemanticReplyValue::Rejected,
        }
    }
}

enum SelectedTraceSemanticReplyValue {
    Shape(SelectedTraceValueShape),
    Boolean(bool),
    Body(SelectedTraceBodyOutcome),
    Rejected,
}

/// One generation-qualified semantic reply.
#[doc(hidden)]
pub struct SelectedTraceSemanticReply {
    generation: SelectedTraceSemanticGeneration,
    value: SelectedTraceSemanticReplyValue,
}

/// Host-only capacities for one selected trace evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceMatchEvaluationCapacity {
    pub tasks: usize,
    pub paths: usize,
    pub bindings: usize,
    pub recipes: usize,
    pub recipe_operands: usize,
    pub values: usize,
}

impl SelectedTraceMatchEvaluationCapacity {
    fn merge(self, other: Self) -> Self {
        Self {
            tasks: self.tasks.max(other.tasks),
            paths: self.paths.max(other.paths),
            bindings: self.bindings.max(other.bindings),
            recipes: self.recipes.max(other.recipes),
            recipe_operands: self.recipe_operands.max(other.recipe_operands),
            values: self.values.max(other.values),
        }
    }
}

/// Why selected trace evaluation could not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceMatchEvaluationRejection {
    EmptyWorkBudget,
    Storage,
    ProgramMalformed,
    SemanticRejected,
    ForeignReply,
    StaleReply,
    DuplicateReply,
    ReplyKindMismatch,
    SystemLimit,
    Terminal,
}

/// Terminal evaluator failure plus charged work.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceMatchEvaluationFailure {
    pub rejection: SelectedTraceMatchEvaluationRejection,
    pub work_charged: usize,
}

/// Bounded selected trace evaluation progress.
#[doc(hidden)]
pub enum SelectedTraceMatchEvaluationProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: SelectedTraceMatchEvaluationCapacity,
    },
    NeedSemantic {
        work_charged: usize,
        request: SelectedTraceSemanticRequest,
    },
    Ready {
        work_charged: usize,
        outcome: SelectedTraceBodyOutcome,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum InputPathStep {
    Root(SelectedTraceInputRole),
    Child(SelectedTraceInputPathStep),
}

pub(crate) struct InputPathNode {
    parent: Option<SelectedTraceInputPathId>,
    step: InputPathStep,
    first_child: Option<SelectedTraceInputPathId>,
    next_sibling: Option<SelectedTraceInputPathId>,
}

/// One inspectable host-only expression recipe node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceValueRecipeOpcode {
    ProgramLiteral(SelectedTraceProgramNode),
    Input(SelectedTraceInputPathId),
    InputRole(SelectedTraceInputRole),
    AllVariables,
    PortableTrue,
    Tuple,
    Cons,
    Map,
    Call(SelectedTraceCallOpcode),
    Sequence,
    /// Live caller continuation metadata with its optional source location.
    CallerLine,
    /// Continuation stack metadata at the depth frozen by compilation.
    CurrentStacktrace {
        /// Effective depth after OTP's compile-time clamp.
        depth: usize,
    },
}

struct ValueRecipeNode {
    opcode: SelectedTraceValueRecipeOpcode,
    first_operand: u32,
    operand_count: u32,
}

/// Borrowed recipe description for an exact semantic lease.
#[doc(hidden)]
pub struct SelectedTraceValueRecipeView<'workspace> {
    pub opcode: SelectedTraceValueRecipeOpcode,
    pub operands: &'workspace [SelectedTraceValueRecipeId],
}

#[derive(Clone, Copy)]
enum PathContinuation {
    Pattern {
        pattern: SourceNodeId,
        next_pattern: Option<u32>,
        remaining: usize,
        parent: SelectedTraceInputPathId,
        next_index: u32,
    },
    MapPattern {
        value_pattern: SourceNodeId,
        next_pair: Option<u32>,
        remaining_pairs: usize,
        map: SelectedTraceInputPathId,
    },
}

#[derive(Clone, Copy)]
enum EvaluationTask {
    ClauseList(SourceNodeId),
    AfterPattern {
        guards: SourceNodeId,
        body: SourceNodeId,
    },
    Pattern {
        pattern: SourceNodeId,
        input: SelectedTraceInputPathId,
    },
    PatternChildren {
        next_pattern: Option<u32>,
        remaining: usize,
        parent: SelectedTraceInputPathId,
        next_index: u32,
    },
    MapPattern {
        next_pair: Option<u32>,
        remaining_pairs: usize,
        map: SelectedTraceInputPathId,
    },
    InternPath {
        parent: SelectedTraceInputPathId,
        step: SelectedTraceInputPathStep,
        candidate: Option<SelectedTraceInputPathId>,
        continuation: PathContinuation,
    },
    GuardList {
        node: SourceNodeId,
        body: SourceNodeId,
    },
    GuardReady {
        tail: SourceNodeId,
        body: SourceNodeId,
    },
    BodyList {
        node: SourceNodeId,
        operand_start: usize,
        saw_expression: bool,
    },
    BodyReady,
    Expression(SourceNodeId),
    ExpressionChildren {
        next: Option<u32>,
        remaining: usize,
    },
    FinishExpression {
        opcode: SelectedTraceValueRecipeOpcode,
        operand_start: usize,
    },
}

#[derive(Clone, Copy)]
enum SemanticContinuation {
    PatternBoolean,
    PatternShape {
        pattern: SourceNodeId,
        input: SelectedTraceInputPathId,
    },
    MapLookup {
        map: SelectedTraceInputPathId,
        key: SourceNodeId,
        value_pattern: SourceNodeId,
        next_pair: Option<u32>,
        remaining_pairs: usize,
    },
    Guard {
        tail: SourceNodeId,
        body: SourceNodeId,
    },
    Body,
}

struct PendingSemantic {
    generation: SelectedTraceSemanticGeneration,
    operation: SelectedTraceSemanticOperation,
    continuation: SemanticContinuation,
    reply: Option<SelectedTraceSemanticReplyValue>,
}

/// Resumable selected trace evaluator over one immutable program.
#[doc(hidden)]
pub struct SelectedTraceMatchEvaluationWorkspace {
    table_result: bool,
    program: Arc<SelectedTraceMatchProgram>,
    identity: u64,
    next_request: u64,
    tasks: Vec<EvaluationTask>,
    pub(crate) paths: Vec<InputPathNode>,
    bindings: Vec<Option<SelectedTraceInputPathId>>,
    recipes: Vec<ValueRecipeNode>,
    recipe_operands: Vec<SelectedTraceValueRecipeId>,
    value_stack: Vec<SelectedTraceValueRecipeId>,
    root_input: Option<SelectedTraceInputPathId>,
    next_clause: Option<SourceNodeId>,
    pending: Option<PendingSemantic>,
    started: bool,
    terminal: bool,
}

fn reserve_evaluation_vec<T>(
    values: &mut Vec<T>,
    required: usize,
) -> Result<(), SelectedTraceMatchEvaluationRejection> {
    if values.capacity() >= required {
        return Ok(());
    }
    values
        .try_reserve_exact(required - values.len())
        .map_err(|_| SelectedTraceMatchEvaluationRejection::Storage)
}

fn no_selected_trace_match() -> SelectedTraceBodyOutcome {
    SelectedTraceBodyOutcome {
        emit: false,
        result_slot: None,
        return_trace: false,
        exception_trace: false,
        silent: None,
        flag_actions: Vec::new().into_boxed_slice(),
    }
}

fn matched_ets_object_pattern() -> SelectedTraceBodyOutcome {
    SelectedTraceBodyOutcome {
        emit: true,
        result_slot: None,
        return_trace: false,
        exception_trace: false,
        silent: None,
        flag_actions: Vec::new().into_boxed_slice(),
    }
}

impl SelectedTraceMatchEvaluationWorkspace {
    /// Start one evaluation. The upper consumer supplies no resident word: it
    /// re-resolves each requested role and path under the lease used to reply.
    #[must_use]
    pub fn new(program: Arc<SelectedTraceMatchProgram>) -> Self {
        let identity = NEXT_SELECTED_TRACE_EVALUATION_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            table_result: false,
            program,
            identity,
            next_request: 0,
            tasks: Vec::new(),
            paths: Vec::new(),
            bindings: Vec::new(),
            recipes: Vec::new(),
            recipe_operands: Vec::new(),
            value_stack: Vec::new(),
            root_input: None,
            next_clause: None,
            pending: None,
            started: false,
            terminal: false,
        }
    }

    /// Share the original immutable source for a term-bearing diagnostic.
    /// The evaluator keeps the same program backing until this result leaves.
    pub fn source_for_diagnostic(&self) -> OwnedTerm {
        self.program.source_for_trace_info()
    }

    /// Whether the retained program uses ordinary table body result semantics.
    #[must_use]
    pub fn is_ets_match_spec(&self) -> bool {
        self.program.is_ets_match_spec()
    }

    /// Evaluate a table match specification while retaining its final value.
    #[must_use]
    pub fn new_ets_select(program: Arc<SelectedTraceMatchProgram>) -> Self {
        let mut workspace = Self::new(program);
        workspace.table_result = true;
        workspace
    }

    /// Whether the table consumer requests values rather than true predicates.
    #[must_use]
    pub const fn returns_table_value(&self) -> bool {
        self.table_result
    }

    fn capacity(&self) -> SelectedTraceMatchEvaluationCapacity {
        SelectedTraceMatchEvaluationCapacity {
            tasks: self.tasks.capacity(),
            paths: self.paths.capacity(),
            bindings: self.bindings.capacity(),
            recipes: self.recipes.capacity(),
            recipe_operands: self.recipe_operands.capacity(),
            values: self.value_stack.capacity(),
        }
    }

    fn has_capacity(&self, required: SelectedTraceMatchEvaluationCapacity) -> bool {
        let current = self.capacity();
        current.tasks >= required.tasks
            && current.paths >= required.paths
            && current.bindings >= required.bindings
            && current.recipes >= required.recipes
            && current.recipe_operands >= required.recipe_operands
            && current.values >= required.values
    }

    /// Grow only rootless host scratch. No program source or trace input is
    /// observed while capacity is acquired.
    ///
    /// # Errors
    ///
    /// Reports a terminal evaluator or refused host scratch allocation.
    pub fn reserve_capacity(
        &mut self,
        required: SelectedTraceMatchEvaluationCapacity,
    ) -> Result<(), SelectedTraceMatchEvaluationRejection> {
        if self.terminal {
            return Err(SelectedTraceMatchEvaluationRejection::Terminal);
        }
        reserve_evaluation_vec(&mut self.tasks, required.tasks)?;
        reserve_evaluation_vec(&mut self.paths, required.paths)?;
        reserve_evaluation_vec(&mut self.bindings, required.bindings)?;
        reserve_evaluation_vec(&mut self.recipes, required.recipes)?;
        reserve_evaluation_vec(&mut self.recipe_operands, required.recipe_operands)?;
        reserve_evaluation_vec(&mut self.value_stack, required.values)
    }

    /// Accept one move-only semantic reply exactly once.
    ///
    /// # Errors
    ///
    /// Rejects terminal state, foreign or stale request generations,
    /// duplicate replies, and a reply kind that differs from the pending
    /// semantic operation. A rejection leaves the pending reply unchanged.
    pub fn accept_reply(
        &mut self,
        reply: SelectedTraceSemanticReply,
    ) -> Result<(), SelectedTraceMatchEvaluationRejection> {
        if self.terminal {
            return Err(SelectedTraceMatchEvaluationRejection::Terminal);
        }
        let Some(pending) = self.pending.as_mut() else {
            return Err(if reply.generation.evaluation == self.identity {
                SelectedTraceMatchEvaluationRejection::StaleReply
            } else {
                SelectedTraceMatchEvaluationRejection::ForeignReply
            });
        };
        if reply.generation.evaluation != self.identity {
            return Err(SelectedTraceMatchEvaluationRejection::ForeignReply);
        }
        if reply.generation.request != pending.generation.request {
            return Err(SelectedTraceMatchEvaluationRejection::StaleReply);
        }
        if pending.reply.is_some() {
            return Err(SelectedTraceMatchEvaluationRejection::DuplicateReply);
        }
        let reply_kind = match &reply.value {
            SelectedTraceSemanticReplyValue::Shape(_) => SelectedTraceSemanticReplyKind::Shape,
            SelectedTraceSemanticReplyValue::Boolean(_) => SelectedTraceSemanticReplyKind::Boolean,
            SelectedTraceSemanticReplyValue::Body(_) => SelectedTraceSemanticReplyKind::Body,
            SelectedTraceSemanticReplyValue::Rejected => SelectedTraceSemanticReplyKind::Rejected,
        };
        if reply_kind != SelectedTraceSemanticReplyKind::Rejected
            && reply_kind != expected_reply_kind(pending.operation)
        {
            return Err(SelectedTraceMatchEvaluationRejection::ReplyKindMismatch);
        }
        pending.reply = Some(reply.value);
        Ok(())
    }

    /// Inspect the root role for one evaluator-issued input path.
    #[must_use]
    pub fn input_path_root(
        &self,
        path: SelectedTraceInputPathId,
    ) -> Option<SelectedTraceInputRole> {
        let mut current = path;
        loop {
            if current.evaluation != self.identity {
                return None;
            }
            let node = self.paths.get(current.ordinal as usize)?;
            match node.step {
                InputPathStep::Root(role) => return Some(role),
                InputPathStep::Child(_) => current = node.parent?,
            }
        }
    }

    /// Inspect one parent-qualified path step. Root paths return `None`.
    #[must_use]
    pub fn input_path_parent_step(
        &self,
        path: SelectedTraceInputPathId,
    ) -> Option<(SelectedTraceInputPathId, SelectedTraceInputPathStep)> {
        if path.evaluation != self.identity {
            return None;
        }
        let node = self.paths.get(path.ordinal as usize)?;
        match node.step {
            InputPathStep::Root(_) => None,
            InputPathStep::Child(step) => Some((node.parent?, step)),
        }
    }

    /// Inspect one program-qualified expression recipe.
    #[must_use]
    pub fn value_recipe(
        &self,
        recipe: SelectedTraceValueRecipeId,
    ) -> Option<SelectedTraceValueRecipeView<'_>> {
        if recipe.evaluation != self.identity {
            return None;
        }
        let node = self.recipes.get(recipe.ordinal as usize)?;
        let start = node.first_operand as usize;
        let end = start.checked_add(node.operand_count as usize)?;
        Some(SelectedTraceValueRecipeView {
            opcode: node.opcode,
            operands: self.recipe_operands.get(start..end)?,
        })
    }

    /// Inspect a qualified program node while settling one semantic request.
    #[must_use]
    pub fn program_node_shape(
        &self,
        node: SelectedTraceProgramNode,
    ) -> Option<SelectedTraceProgramNodeShape<'_>> {
        self.program.program_node_shape(node)
    }

    /// Open a qualified literal cursor from the evaluator's retained program.
    /// The canonical program source remains owned by this workspace.
    ///
    /// # Errors
    ///
    /// Rejects a foreign program identity or an absent literal node ordinal.
    pub fn literal_cursor(
        &self,
        node: SelectedTraceProgramNode,
    ) -> Result<SelectedTraceProgramLiteralCursor, SelectedTraceProgramLiteralRejection<()>> {
        self.program.literal_cursor(node)
    }

    /// Number of variable slots in the current evaluator-owned binding cohort.
    /// Unbound slots remain absent from the ordered all-variables result.
    #[must_use]
    pub fn variable_slot_count(&self) -> usize {
        self.bindings.len()
    }

    /// Resolve one compact binding ordinal for the ordered `$$` result.
    /// ETS labels may be sparse; an ordinal is not the original numeric label.
    /// Trace bindings retain their existing dense numeric ordering.
    #[must_use]
    pub fn variable_input_path_at_slot(&self, slot: usize) -> Option<SelectedTraceInputPathId> {
        self.bindings.get(slot).copied().flatten()
    }

    /// Resolve one variable slot to its exact input path for the current
    /// clause. OTP accepts the canonical `$0` spelling as variable zero.
    #[must_use]
    pub fn variable_input_path(&self, variable: u32) -> Option<SelectedTraceInputPathId> {
        let index = self.program.variable_labels.binary_search(&variable).ok()?;
        self.bindings.get(index).copied().flatten()
    }

    fn fail(
        &mut self,
        rejection: SelectedTraceMatchEvaluationRejection,
        work_charged: usize,
    ) -> SelectedTraceMatchEvaluationFailure {
        self.terminal = true;
        self.tasks.clear();
        self.pending = None;
        SelectedTraceMatchEvaluationFailure {
            rejection,
            work_charged,
        }
    }

    fn task_requirement(&self, push_count: usize) -> SelectedTraceMatchEvaluationCapacity {
        self.capacity().merge(SelectedTraceMatchEvaluationCapacity {
            tasks: self.tasks.len().saturating_add(push_count.max(1)),
            ..Default::default()
        })
    }

    fn restore_task_for_capacity(
        &mut self,
        task: EvaluationTask,
        required: SelectedTraceMatchEvaluationCapacity,
        work_charged: usize,
    ) -> SelectedTraceMatchEvaluationProgress {
        self.tasks.push(task);
        SelectedTraceMatchEvaluationProgress::NeedCapacity {
            work_charged,
            required: self.capacity().merge(required),
        }
    }

    fn issue_semantic(
        &mut self,
        operation: SelectedTraceSemanticOperation,
        continuation: SemanticContinuation,
    ) -> Result<(), SelectedTraceMatchEvaluationRejection> {
        if self.pending.is_some() {
            return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
        }
        self.next_request = self
            .next_request
            .checked_add(1)
            .ok_or(SelectedTraceMatchEvaluationRejection::SystemLimit)?;
        self.pending = Some(PendingSemantic {
            generation: SelectedTraceSemanticGeneration {
                evaluation: self.identity,
                request: self.next_request,
            },
            operation,
            continuation,
            reply: None,
        });
        Ok(())
    }

    fn reset_for_next_clause(&mut self) -> Option<SelectedTraceBodyOutcome> {
        self.tasks.clear();
        self.bindings.fill(None);
        self.recipes.clear();
        self.recipe_operands.clear();
        self.value_stack.clear();
        if let Some(next) = self.next_clause.take() {
            self.tasks.push(EvaluationTask::ClauseList(next));
            None
        } else {
            Some(no_selected_trace_match())
        }
    }

    fn source_node(
        &self,
        id: SourceNodeId,
    ) -> Result<&SourceNode, SelectedTraceMatchEvaluationRejection> {
        self.program
            .node(id)
            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)
    }

    fn program_node(&self, node: SourceNodeId) -> SelectedTraceProgramNode {
        SelectedTraceProgramNode {
            program: self.program.identity,
            ordinal: node.0,
        }
    }

    fn path_index(
        &self,
        path: SelectedTraceInputPathId,
    ) -> Result<usize, SelectedTraceMatchEvaluationRejection> {
        (path.evaluation == self.identity)
            .then_some(path.ordinal as usize)
            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)
    }

    fn source_edge(&self, id: u32) -> Result<SourceEdge, SelectedTraceMatchEvaluationRejection> {
        self.program
            .edges
            .get(id as usize)
            .copied()
            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)
    }

    fn two_source_children(
        &self,
        id: SourceNodeId,
    ) -> Result<(SourceNodeId, SourceNodeId), SelectedTraceMatchEvaluationRejection> {
        let node = self.source_node(id)?;
        let first = self.source_edge(
            node.first_child
                .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
        )?;
        let second = self.source_edge(
            first
                .next
                .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
        )?;
        if second.next.is_some() {
            return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
        }
        Ok((first.child, second.child))
    }

    fn three_source_children(
        &self,
        id: SourceNodeId,
    ) -> Result<(SourceNodeId, SourceNodeId, SourceNodeId), SelectedTraceMatchEvaluationRejection>
    {
        let node = self.source_node(id)?;
        let first = self.source_edge(
            node.first_child
                .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
        )?;
        let second = self.source_edge(
            first
                .next
                .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
        )?;
        let third = self.source_edge(
            second
                .next
                .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
        )?;
        if third.next.is_some() {
            return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
        }
        Ok((first.child, second.child, third.child))
    }

    fn push_continuation(
        &mut self,
        continuation: PathContinuation,
        path: SelectedTraceInputPathId,
    ) {
        match continuation {
            PathContinuation::Pattern {
                pattern,
                next_pattern,
                remaining,
                parent,
                next_index,
            } => {
                self.tasks.push(EvaluationTask::PatternChildren {
                    next_pattern,
                    remaining,
                    parent,
                    next_index,
                });
                self.tasks.push(EvaluationTask::Pattern {
                    pattern,
                    input: path,
                });
            }
            PathContinuation::MapPattern {
                value_pattern,
                next_pair,
                remaining_pairs,
                map,
            } => {
                self.tasks.push(EvaluationTask::MapPattern {
                    next_pair,
                    remaining_pairs,
                    map,
                });
                self.tasks.push(EvaluationTask::Pattern {
                    pattern: value_pattern,
                    input: path,
                });
            }
        }
    }

    fn expected_pattern_shape(
        opcode: SelectedTracePatternOpcode,
        source: &SourceNodeKind,
        shape: &SelectedTraceValueShape,
    ) -> bool {
        match (opcode, source, shape) {
            (
                SelectedTracePatternOpcode::Tuple,
                SourceNodeKind::Tuple { arity: expected },
                SelectedTraceValueShape::Tuple { arity },
            ) => expected == arity,
            (
                SelectedTracePatternOpcode::Cons,
                SourceNodeKind::Cons,
                SelectedTraceValueShape::Cons,
            ) => true,
            (
                SelectedTracePatternOpcode::MapSubset,
                SourceNodeKind::Map { .. },
                SelectedTraceValueShape::Map { .. },
            ) => true,
            _ => false,
        }
    }

    fn expression_plan(
        &self,
        expression: SourceNodeId,
    ) -> Result<
        (SelectedTraceValueRecipeOpcode, Option<u32>, usize),
        SelectedTraceMatchEvaluationRejection,
    > {
        let source = self.source_node(expression)?;
        let opcode = source
            .expression_opcode
            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
        Ok(match opcode {
            SelectedTraceExpressionOpcode::MatchedObject => (
                SelectedTraceValueRecipeOpcode::Input(
                    self.root_input
                        .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                ),
                None,
                0,
            ),
            SelectedTraceExpressionOpcode::AllVariables => {
                (SelectedTraceValueRecipeOpcode::AllVariables, None, 0)
            }
            SelectedTraceExpressionOpcode::Variable(variable) => (
                SelectedTraceValueRecipeOpcode::Input(
                    self.bindings
                        .get(
                            self.program
                                .variable_labels
                                .binary_search(&variable)
                                .map_err(|_| {
                                    SelectedTraceMatchEvaluationRejection::ProgramMalformed
                                })?,
                        )
                        .copied()
                        .flatten()
                        .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                ),
                None,
                0,
            ),
            SelectedTraceExpressionOpcode::Literal => (
                SelectedTraceValueRecipeOpcode::ProgramLiteral(self.program_node(expression)),
                None,
                0,
            ),
            SelectedTraceExpressionOpcode::TupleConstructor { tuple } => {
                let tuple_node = self.source_node(tuple)?;
                let SourceNodeKind::Tuple { arity } = tuple_node.kind else {
                    return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                };
                (
                    SelectedTraceValueRecipeOpcode::Tuple,
                    tuple_node.first_child,
                    arity,
                )
            }
            SelectedTraceExpressionOpcode::Cons => {
                (SelectedTraceValueRecipeOpcode::Cons, source.first_child, 2)
            }
            SelectedTraceExpressionOpcode::MapConstructor => {
                let SourceNodeKind::Map { pair_count } = source.kind else {
                    return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                };
                (
                    SelectedTraceValueRecipeOpcode::Map,
                    source.first_child,
                    pair_count
                        .checked_mul(2)
                        .ok_or(SelectedTraceMatchEvaluationRejection::SystemLimit)?,
                )
            }
            SelectedTraceExpressionOpcode::Call(call) => {
                let SourceNodeKind::Tuple { arity } = source.kind else {
                    return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                };
                let operator = self.source_edge(
                    source
                        .first_child
                        .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                )?;
                match call {
                    SelectedTraceCallOpcode::Constant => {
                        let literal = self.source_edge(
                            operator
                                .next
                                .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                        )?;
                        if literal.next.is_some() {
                            return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                        }
                        (
                            SelectedTraceValueRecipeOpcode::ProgramLiteral(
                                self.program_node(literal.child),
                            ),
                            None,
                            0,
                        )
                    }
                    SelectedTraceCallOpcode::SelfPid => (
                        SelectedTraceValueRecipeOpcode::InputRole(SelectedTraceInputRole::SelfPid),
                        None,
                        0,
                    ),
                    SelectedTraceCallOpcode::Caller => (
                        SelectedTraceValueRecipeOpcode::InputRole(
                            SelectedTraceInputRole::CallerMfa,
                        ),
                        None,
                        0,
                    ),
                    SelectedTraceCallOpcode::CallerLine => {
                        (SelectedTraceValueRecipeOpcode::CallerLine, None, 0)
                    }
                    SelectedTraceCallOpcode::CurrentStacktrace => {
                        let depth = if arity == 1 {
                            self.program.backtrace_depth
                        } else {
                            let edge = self.source_edge(operator.next.ok_or(
                                SelectedTraceMatchEvaluationRejection::ProgramMalformed,
                            )?)?;
                            let SourceNodeKind::Small(depth) = self.source_node(edge.child)?.kind
                            else {
                                return Err(
                                    SelectedTraceMatchEvaluationRejection::ProgramMalformed,
                                );
                            };
                            usize::try_from(depth)
                                .unwrap_or(usize::MAX)
                                .min(self.program.backtrace_depth)
                        };
                        (
                            SelectedTraceValueRecipeOpcode::CurrentStacktrace { depth },
                            None,
                            0,
                        )
                    }
                    SelectedTraceCallOpcode::ProcessDump => (
                        SelectedTraceValueRecipeOpcode::InputRole(
                            SelectedTraceInputRole::ProcessDump,
                        ),
                        None,
                        0,
                    ),
                    _ => (
                        SelectedTraceValueRecipeOpcode::Call(call),
                        operator.next,
                        arity
                            .checked_sub(1)
                            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                    ),
                }
            }
        })
    }

    fn add_recipe(
        &mut self,
        opcode: SelectedTraceValueRecipeOpcode,
        operand_start: usize,
    ) -> Result<SelectedTraceValueRecipeId, SelectedTraceMatchEvaluationRejection> {
        let operand_count = self
            .value_stack
            .len()
            .checked_sub(operand_start)
            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
        let first_operand = u32::try_from(self.recipe_operands.len())
            .map_err(|_| SelectedTraceMatchEvaluationRejection::SystemLimit)?;
        let operand_count_u32 = u32::try_from(operand_count)
            .map_err(|_| SelectedTraceMatchEvaluationRejection::SystemLimit)?;
        self.recipe_operands
            .extend_from_slice(&self.value_stack[operand_start..]);
        self.value_stack.truncate(operand_start);
        let recipe = SelectedTraceValueRecipeId {
            evaluation: self.identity,
            ordinal: u32::try_from(self.recipes.len())
                .map_err(|_| SelectedTraceMatchEvaluationRejection::SystemLimit)?,
        };
        self.recipes.push(ValueRecipeNode {
            opcode,
            first_operand,
            operand_count: operand_count_u32,
        });
        self.value_stack.push(recipe);
        Ok(recipe)
    }

    fn pending_progress(&self, work_charged: usize) -> SelectedTraceMatchEvaluationProgress {
        let pending = self
            .pending
            .as_ref()
            .expect("semantic progress retains its request");
        SelectedTraceMatchEvaluationProgress::NeedSemantic {
            work_charged,
            request: SelectedTraceSemanticRequest {
                generation: pending.generation,
                operation: pending.operation,
            },
        }
    }

    fn handle_semantic_reply(
        &mut self,
        pending: PendingSemantic,
    ) -> Result<Option<SelectedTraceBodyOutcome>, SelectedTraceMatchEvaluationRejection> {
        let reply = pending
            .reply
            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
        if matches!(reply, SelectedTraceSemanticReplyValue::Rejected) {
            return Err(SelectedTraceMatchEvaluationRejection::SemanticRejected);
        }
        match (pending.continuation, reply) {
            (
                SemanticContinuation::PatternBoolean,
                SelectedTraceSemanticReplyValue::Boolean(true),
            ) => {}
            (
                SemanticContinuation::PatternBoolean,
                SelectedTraceSemanticReplyValue::Boolean(false),
            ) => {
                return Ok(self.reset_for_next_clause());
            }
            (
                SemanticContinuation::PatternShape { pattern, input },
                SelectedTraceSemanticReplyValue::Shape(shape),
            ) => {
                let source = self.source_node(pattern)?;
                let opcode = source
                    .pattern_opcode
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
                if !Self::expected_pattern_shape(opcode, &source.kind, &shape) {
                    return Ok(self.reset_for_next_clause());
                }
                match opcode {
                    SelectedTracePatternOpcode::Tuple => {
                        let SourceNodeKind::Tuple { arity } = source.kind else {
                            return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                        };
                        self.tasks.push(EvaluationTask::PatternChildren {
                            next_pattern: source.first_child,
                            remaining: arity,
                            parent: input,
                            next_index: 0,
                        });
                    }
                    SelectedTracePatternOpcode::Cons => {
                        self.tasks.push(EvaluationTask::PatternChildren {
                            next_pattern: source.first_child,
                            remaining: 2,
                            parent: input,
                            next_index: 0,
                        });
                    }
                    SelectedTracePatternOpcode::MapSubset => {
                        let SourceNodeKind::Map { pair_count } = source.kind else {
                            return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                        };
                        self.tasks.push(EvaluationTask::MapPattern {
                            next_pair: source.first_child,
                            remaining_pairs: pair_count,
                            map: input,
                        });
                    }
                    _ => return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed),
                }
            }
            (
                SemanticContinuation::MapLookup {
                    map,
                    key,
                    value_pattern,
                    next_pair,
                    remaining_pairs,
                },
                SelectedTraceSemanticReplyValue::Boolean(true),
            ) => {
                let candidate = self
                    .paths
                    .get(self.path_index(map)?)
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?
                    .first_child;
                self.tasks.push(EvaluationTask::InternPath {
                    parent: map,
                    step: SelectedTraceInputPathStep::MapValue(self.program_node(key)),
                    candidate,
                    continuation: PathContinuation::MapPattern {
                        value_pattern,
                        next_pair,
                        remaining_pairs,
                        map,
                    },
                });
            }
            (
                SemanticContinuation::MapLookup { .. },
                SelectedTraceSemanticReplyValue::Boolean(false),
            ) => {
                return Ok(self.reset_for_next_clause());
            }
            (
                SemanticContinuation::Guard { tail, body },
                SelectedTraceSemanticReplyValue::Boolean(true),
            ) => self
                .tasks
                .push(EvaluationTask::GuardList { node: tail, body }),
            (
                SemanticContinuation::Guard { .. },
                SelectedTraceSemanticReplyValue::Boolean(false),
            ) => return Ok(self.reset_for_next_clause()),
            (SemanticContinuation::Body, SelectedTraceSemanticReplyValue::Body(outcome)) => {
                return Ok(Some(outcome));
            }
            _ => return Err(SelectedTraceMatchEvaluationRejection::ReplyKindMismatch),
        }
        Ok(None)
    }

    /// Resume under one positive deterministic work budget. Each task,
    /// semantic reply, path collision probe, container edge, and recipe/action
    /// build charges one unit before the continuation advances.
    ///
    /// # Errors
    ///
    /// Reports an empty budget, terminal evaluator, malformed program,
    /// rejected semantic operation or reply kind, storage refusal, or the
    /// evaluator's correctness limit, with work already charged.
    ///
    /// # Panics
    ///
    /// Panics if a checked pending semantic request disappears before its
    /// reply is consumed, violating the evaluator's internal state invariant.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<SelectedTraceMatchEvaluationProgress, SelectedTraceMatchEvaluationFailure> {
        if work_budget == 0 {
            return Err(self.fail(SelectedTraceMatchEvaluationRejection::EmptyWorkBudget, 0));
        }
        if self.terminal {
            return Err(SelectedTraceMatchEvaluationFailure {
                rejection: SelectedTraceMatchEvaluationRejection::Terminal,
                work_charged: 0,
            });
        }
        let mut work_charged = 0;
        while work_charged < work_budget {
            if let Some(pending) = self.pending.as_ref() {
                if pending.reply.is_none() {
                    return Ok(self.pending_progress(work_charged));
                }
                let pending = self.pending.take().expect("checked pending request");
                work_charged += 1;
                match self.handle_semantic_reply(pending) {
                    Ok(Some(outcome)) => {
                        self.terminal = true;
                        return Ok(SelectedTraceMatchEvaluationProgress::Ready {
                            work_charged,
                            outcome,
                        });
                    }
                    Ok(None) => continue,
                    Err(rejection) => return Err(self.fail(rejection, work_charged)),
                }
            }

            if !self.started {
                let required = self.capacity().merge(SelectedTraceMatchEvaluationCapacity {
                    tasks: 1,
                    paths: 1,
                    bindings: self.program.variable_slots,
                    ..Default::default()
                });
                if !self.has_capacity(required) {
                    return Ok(SelectedTraceMatchEvaluationProgress::NeedCapacity {
                        work_charged,
                        required,
                    });
                }
                self.bindings.resize(self.program.variable_slots, None);
                self.paths.push(InputPathNode {
                    parent: None,
                    step: InputPathStep::Root(SelectedTraceInputRole::MatchedObject),
                    first_child: None,
                    next_sibling: None,
                });
                let root_input = SelectedTraceInputPathId {
                    evaluation: self.identity,
                    ordinal: 0,
                };
                self.root_input = Some(root_input);
                self.tasks.push(if self.program.ets_pattern {
                    EvaluationTask::Pattern {
                        pattern: self.program.root,
                        input: root_input,
                    }
                } else {
                    EvaluationTask::ClauseList(self.program.root)
                });
                self.started = true;
                work_charged += 1;
                continue;
            }

            let Some(task) = self.tasks.pop() else {
                self.terminal = true;
                return Ok(SelectedTraceMatchEvaluationProgress::Ready {
                    work_charged,
                    outcome: if self.program.ets_pattern {
                        matched_ets_object_pattern()
                    } else {
                        no_selected_trace_match()
                    },
                });
            };

            let step_result = self.run_task(task, work_charged);
            match step_result {
                Ok(TaskRun::Advanced) => {
                    work_charged += 1;
                }
                Ok(TaskRun::NeedCapacity(required)) => {
                    return Ok(self.restore_task_for_capacity(task, required, work_charged));
                }
                Ok(TaskRun::NeedSemantic) => {
                    work_charged += 1;
                    return Ok(self.pending_progress(work_charged));
                }
                Ok(TaskRun::Ready(outcome)) => {
                    work_charged += 1;
                    self.terminal = true;
                    return Ok(SelectedTraceMatchEvaluationProgress::Ready {
                        work_charged,
                        outcome,
                    });
                }
                Err(rejection) => return Err(self.fail(rejection, work_charged + 1)),
            }
        }
        Ok(SelectedTraceMatchEvaluationProgress::Pending { work_charged })
    }
}

enum TaskRun {
    Advanced,
    NeedCapacity(SelectedTraceMatchEvaluationCapacity),
    NeedSemantic,
    Ready(SelectedTraceBodyOutcome),
}

impl SelectedTraceMatchEvaluationWorkspace {
    fn run_task(
        &mut self,
        task: EvaluationTask,
        _work_charged: usize,
    ) -> Result<TaskRun, SelectedTraceMatchEvaluationRejection> {
        match task {
            EvaluationTask::ClauseList(node) => match self.source_node(node)?.kind {
                SourceNodeKind::Nil => Ok(TaskRun::Ready(no_selected_trace_match())),
                SourceNodeKind::Cons => {
                    let required = self.task_requirement(2);
                    if !self.has_capacity(required) {
                        return Ok(TaskRun::NeedCapacity(required));
                    }
                    let (clause, tail) = self.two_source_children(node)?;
                    let (pattern, guards, body) = self.three_source_children(clause)?;
                    self.bindings.fill(None);
                    self.recipes.clear();
                    self.recipe_operands.clear();
                    self.value_stack.clear();
                    self.next_clause = Some(tail);
                    self.tasks
                        .push(EvaluationTask::AfterPattern { guards, body });
                    self.tasks.push(EvaluationTask::Pattern {
                        pattern,
                        input: self
                            .root_input
                            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                    });
                    Ok(TaskRun::Advanced)
                }
                _ => Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed),
            },
            EvaluationTask::AfterPattern { guards, body } => {
                let required = self.task_requirement(1);
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                self.tasks
                    .push(EvaluationTask::GuardList { node: guards, body });
                Ok(TaskRun::Advanced)
            }
            EvaluationTask::Pattern { pattern, input } => {
                let source = self.source_node(pattern)?;
                let opcode = source
                    .pattern_opcode
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
                match opcode {
                    SelectedTracePatternOpcode::Wildcard => Ok(TaskRun::Advanced),
                    SelectedTracePatternOpcode::Bind(variable) => {
                        let index = self
                            .program
                            .variable_labels
                            .binary_search(&variable)
                            .map_err(|_| SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
                        let slot = self
                            .bindings
                            .get_mut(index)
                            .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
                        if let Some(previous) = *slot {
                            self.issue_semantic(
                                SelectedTraceSemanticOperation::ExactInputs {
                                    left: previous,
                                    right: input,
                                },
                                SemanticContinuation::PatternBoolean,
                            )?;
                            Ok(TaskRun::NeedSemantic)
                        } else {
                            *slot = Some(input);
                            Ok(TaskRun::Advanced)
                        }
                    }
                    SelectedTracePatternOpcode::Literal => {
                        self.issue_semantic(
                            SelectedTraceSemanticOperation::ExactInputLiteral {
                                input,
                                literal: self.program_node(pattern),
                            },
                            SemanticContinuation::PatternBoolean,
                        )?;
                        Ok(TaskRun::NeedSemantic)
                    }
                    SelectedTracePatternOpcode::Tuple
                    | SelectedTracePatternOpcode::Cons
                    | SelectedTracePatternOpcode::MapSubset => {
                        let required = self.task_requirement(1);
                        if !self.has_capacity(required) {
                            return Ok(TaskRun::NeedCapacity(required));
                        }
                        self.issue_semantic(
                            SelectedTraceSemanticOperation::Describe { input },
                            SemanticContinuation::PatternShape { pattern, input },
                        )?;
                        Ok(TaskRun::NeedSemantic)
                    }
                }
            }
            EvaluationTask::PatternChildren {
                next_pattern,
                remaining,
                parent,
                next_index,
            } => {
                if remaining == 0 {
                    return if next_pattern.is_none() {
                        Ok(TaskRun::Advanced)
                    } else {
                        Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed)
                    };
                }
                let required = self.task_requirement(2);
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                let edge = self.source_edge(
                    next_pattern.ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                )?;
                let candidate = self
                    .paths
                    .get(self.path_index(parent)?)
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?
                    .first_child;
                self.tasks.push(EvaluationTask::InternPath {
                    parent,
                    step: SelectedTraceInputPathStep::Child(next_index),
                    candidate,
                    continuation: PathContinuation::Pattern {
                        pattern: edge.child,
                        next_pattern: edge.next,
                        remaining: remaining - 1,
                        parent,
                        next_index: next_index
                            .checked_add(1)
                            .ok_or(SelectedTraceMatchEvaluationRejection::SystemLimit)?,
                    },
                });
                Ok(TaskRun::Advanced)
            }
            EvaluationTask::MapPattern {
                next_pair,
                remaining_pairs,
                map,
            } => {
                if remaining_pairs == 0 {
                    return if next_pair.is_none() {
                        Ok(TaskRun::Advanced)
                    } else {
                        Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed)
                    };
                }
                let required = self.task_requirement(1);
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                let key_edge = self.source_edge(
                    next_pair.ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                )?;
                let value_edge = self.source_edge(
                    key_edge
                        .next
                        .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                )?;
                self.issue_semantic(
                    SelectedTraceSemanticOperation::MapLookup {
                        map,
                        key: self.program_node(key_edge.child),
                    },
                    SemanticContinuation::MapLookup {
                        map,
                        key: key_edge.child,
                        value_pattern: value_edge.child,
                        next_pair: value_edge.next,
                        remaining_pairs: remaining_pairs - 1,
                    },
                )?;
                Ok(TaskRun::NeedSemantic)
            }
            EvaluationTask::InternPath {
                parent,
                step,
                candidate,
                continuation,
            } => {
                if let Some(candidate_id) = candidate {
                    let candidate_node = self
                        .paths
                        .get(self.path_index(candidate_id)?)
                        .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
                    if candidate_node.parent == Some(parent)
                        && candidate_node.step == InputPathStep::Child(step)
                    {
                        let required = self.task_requirement(2);
                        if !self.has_capacity(required) {
                            return Ok(TaskRun::NeedCapacity(required));
                        }
                        self.push_continuation(continuation, candidate_id);
                    } else {
                        let required = self.task_requirement(1);
                        if !self.has_capacity(required) {
                            return Ok(TaskRun::NeedCapacity(required));
                        }
                        self.tasks.push(EvaluationTask::InternPath {
                            parent,
                            step,
                            candidate: candidate_node.next_sibling,
                            continuation,
                        });
                    }
                    return Ok(TaskRun::Advanced);
                }
                let required = self.capacity().merge(SelectedTraceMatchEvaluationCapacity {
                    tasks: self.tasks.len().saturating_add(2),
                    paths: self.paths.len().saturating_add(1),
                    ..Default::default()
                });
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                let path = SelectedTraceInputPathId {
                    evaluation: self.identity,
                    ordinal: u32::try_from(self.paths.len())
                        .map_err(|_| SelectedTraceMatchEvaluationRejection::SystemLimit)?,
                };
                let first_child = self
                    .paths
                    .get(self.path_index(parent)?)
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?
                    .first_child;
                self.paths.push(InputPathNode {
                    parent: Some(parent),
                    step: InputPathStep::Child(step),
                    first_child: None,
                    next_sibling: first_child,
                });
                let parent_index = self.path_index(parent)?;
                self.paths
                    .get_mut(parent_index)
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?
                    .first_child = Some(path);
                self.push_continuation(continuation, path);
                Ok(TaskRun::Advanced)
            }
            EvaluationTask::GuardList { node, body } => match self.source_node(node)?.kind {
                SourceNodeKind::Nil => {
                    let required = self.task_requirement(1);
                    if !self.has_capacity(required) {
                        return Ok(TaskRun::NeedCapacity(required));
                    }
                    self.recipes.clear();
                    self.recipe_operands.clear();
                    self.value_stack.clear();
                    self.tasks.push(EvaluationTask::BodyList {
                        node: body,
                        operand_start: 0,
                        saw_expression: false,
                    });
                    Ok(TaskRun::Advanced)
                }
                SourceNodeKind::Cons => {
                    let required = self.task_requirement(2);
                    if !self.has_capacity(required) {
                        return Ok(TaskRun::NeedCapacity(required));
                    }
                    let (guard, tail) = self.two_source_children(node)?;
                    self.recipes.clear();
                    self.recipe_operands.clear();
                    self.value_stack.clear();
                    self.tasks.push(EvaluationTask::GuardReady { tail, body });
                    self.tasks.push(EvaluationTask::Expression(guard));
                    Ok(TaskRun::Advanced)
                }
                _ => Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed),
            },
            EvaluationTask::GuardReady { tail, body } => {
                if self.value_stack.len() != 1 {
                    return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                }
                let required = self.task_requirement(1);
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                self.issue_semantic(
                    SelectedTraceSemanticOperation::EvaluateGuard {
                        recipe: self.value_stack[0],
                    },
                    SemanticContinuation::Guard { tail, body },
                )?;
                Ok(TaskRun::NeedSemantic)
            }
            EvaluationTask::BodyList {
                node,
                operand_start,
                saw_expression,
            } => match self.source_node(node)?.kind {
                SourceNodeKind::Nil => {
                    let additional_recipe = 1;
                    let additional_operands = usize::from(saw_expression)
                        .checked_mul(self.value_stack.len().saturating_sub(operand_start))
                        .ok_or(SelectedTraceMatchEvaluationRejection::SystemLimit)?;
                    let required = self.capacity().merge(SelectedTraceMatchEvaluationCapacity {
                        tasks: self.tasks.len().saturating_add(1),
                        recipes: self.recipes.len().saturating_add(additional_recipe),
                        recipe_operands: self
                            .recipe_operands
                            .len()
                            .saturating_add(additional_operands),
                        values: self.value_stack.len().saturating_add(1),
                        ..Default::default()
                    });
                    if !self.has_capacity(required) {
                        return Ok(TaskRun::NeedCapacity(required));
                    }
                    if saw_expression {
                        self.add_recipe(SelectedTraceValueRecipeOpcode::Sequence, operand_start)?;
                    } else {
                        self.add_recipe(
                            SelectedTraceValueRecipeOpcode::PortableTrue,
                            operand_start,
                        )?;
                    }
                    self.tasks.push(EvaluationTask::BodyReady);
                    Ok(TaskRun::Advanced)
                }
                SourceNodeKind::Cons => {
                    let required = self.task_requirement(2);
                    if !self.has_capacity(required) {
                        return Ok(TaskRun::NeedCapacity(required));
                    }
                    let (expression, tail) = self.two_source_children(node)?;
                    self.tasks.push(EvaluationTask::BodyList {
                        node: tail,
                        operand_start,
                        saw_expression: true,
                    });
                    self.tasks.push(EvaluationTask::Expression(expression));
                    Ok(TaskRun::Advanced)
                }
                _ => Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed),
            },
            EvaluationTask::BodyReady => {
                if self.value_stack.len() != 1 {
                    return Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed);
                }
                self.issue_semantic(
                    SelectedTraceSemanticOperation::EvaluateBody {
                        recipe: self.value_stack[0],
                    },
                    SemanticContinuation::Body,
                )?;
                Ok(TaskRun::NeedSemantic)
            }
            EvaluationTask::Expression(expression) => {
                let (opcode, next, remaining) = self.expression_plan(expression)?;
                let push_count = if remaining == 0 { 1 } else { 2 };
                let required = self.task_requirement(push_count);
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                let operand_start = self.value_stack.len();
                self.tasks.push(EvaluationTask::FinishExpression {
                    opcode,
                    operand_start,
                });
                if remaining != 0 {
                    self.tasks
                        .push(EvaluationTask::ExpressionChildren { next, remaining });
                }
                Ok(TaskRun::Advanced)
            }
            EvaluationTask::ExpressionChildren { next, remaining } => {
                if remaining == 0 {
                    return if next.is_none() {
                        Ok(TaskRun::Advanced)
                    } else {
                        Err(SelectedTraceMatchEvaluationRejection::ProgramMalformed)
                    };
                }
                let required = self.task_requirement(2);
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                let edge = self.source_edge(
                    next.ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?,
                )?;
                self.tasks.push(EvaluationTask::ExpressionChildren {
                    next: edge.next,
                    remaining: remaining - 1,
                });
                self.tasks.push(EvaluationTask::Expression(edge.child));
                Ok(TaskRun::Advanced)
            }
            EvaluationTask::FinishExpression {
                opcode,
                operand_start,
            } => {
                let operand_count = self
                    .value_stack
                    .len()
                    .checked_sub(operand_start)
                    .ok_or(SelectedTraceMatchEvaluationRejection::ProgramMalformed)?;
                let required = self.capacity().merge(SelectedTraceMatchEvaluationCapacity {
                    recipes: self.recipes.len().saturating_add(1),
                    recipe_operands: self.recipe_operands.len().saturating_add(operand_count),
                    values: operand_start.saturating_add(1),
                    ..Default::default()
                });
                if !self.has_capacity(required) {
                    return Ok(TaskRun::NeedCapacity(required));
                }
                self.add_recipe(opcode, operand_start)?;
                Ok(TaskRun::Advanced)
            }
        }
    }
}

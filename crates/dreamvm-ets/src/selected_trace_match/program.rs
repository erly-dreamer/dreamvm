//! Compiled program model: the syntax index, program and compiled-spec objects, node shapes, literal cursor, and the source index builder.

use std::sync::Arc;

use dreamvm_bif_traits::TraceMatchSpecTarget;
use dreamvm_term::{
    FragmentBigIntSign, OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
    OwnedTermFunHeader, OwnedTermNodeSource, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use erly_symbols::Atom;

// @generated-imports
use super::opcodes::{SelectedTraceExpressionOpcode, SelectedTracePatternOpcode};
use super::{
    MAX_SELECTED_TRACE_PATTERN_NODES, SelectedTraceMatchCompileCapacity,
    SelectedTraceMatchCompileRejection,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SourceNodeId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceScalarClass {
    Float,
    Reference,
    Port,
    Pid,
}

pub(crate) enum SourceNodeKind {
    Small(i64),
    Atom(Atom),
    Nil,
    Scalar(SourceScalarClass),
    BigInt {
        sign: FragmentBigIntSign,
        limb_count: usize,
    },
    Binary {
        bit_len: u64,
    },
    Tuple {
        arity: usize,
    },
    Cons,
    Map {
        pair_count: usize,
    },
    Fun(OwnedTermFunHeader),
    NativeRecord {
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
    },
}

pub(crate) struct SourceNode {
    pub(crate) kind: SourceNodeKind,
    pub(crate) parent: Option<SourceNodeId>,
    pub(crate) parent_child: u32,
    pub(crate) event_start: usize,
    pub(crate) event_end: usize,
    pub(crate) first_child: Option<u32>,
    last_child: Option<u32>,
    pub(crate) pattern_opcode: Option<SelectedTracePatternOpcode>,
    pub(crate) expression_opcode: Option<SelectedTraceExpressionOpcode>,
    pub(crate) ordered_variable: bool,
    pub(crate) ordered_map: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceEdge {
    pub(crate) child: SourceNodeId,
    pub(crate) next: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceFrameKind {
    Compound,
    BigInt {
        expected_limbs: usize,
        visited_limbs: usize,
    },
    Binary {
        expected_bits: u64,
        visited_bits: u64,
    },
    NativeRecord {
        expected_fields: usize,
        visited_fields: usize,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceFrame {
    node: SourceNodeId,
    expected_children: usize,
    visited_children: usize,
    kind: SourceFrameKind,
}

/// One immutable selected trace program.
///
/// The source is the sole retained BEAM-value owner. The syntax index contains
/// rootless identities and structural metadata only. Arbitrary literal
/// binaries, bignum limbs, and compound payloads remain solely in `source` and
/// are observed later by node ordinal through a bounded cursor restart.
#[doc(hidden)]
pub struct SelectedTraceMatchProgram {
    pub(crate) identity: u64,
    pub(crate) source: OwnedTerm,
    pub(crate) original_source: Option<OwnedTerm>,
    pub(crate) target: TraceMatchSpecTarget,
    pub(crate) backtrace_depth: usize,
    pub(crate) nodes: Vec<SourceNode>,
    pub(crate) edges: Vec<SourceEdge>,
    pub(crate) root: SourceNodeId,
    pub(crate) variable_slots: usize,
    pub(crate) variable_labels: Vec<u32>,
    pub(crate) ets_pattern: bool,
    pub(crate) ets_object: bool,
    pub(crate) ets_match_spec: bool,
    pub(crate) ets_replace_keypos: Option<usize>,
    pub(crate) ets_ordered_bounds: bool,
    pub(crate) ets_events: Option<Vec<OwnedTermBoundedVisitEvent>>,
    pub(crate) ets_node_owners: Vec<Option<OwnedTermNodeSource>>,
}

/// VM-qualified opaque owner of an ETS table-dialect compiled program.
///
/// The reference payload owns the syntax source directly. It has no directory
/// strong entry and contains no process word. The existing ETS registry retains
/// only a weak same-VM recovery observer.
#[doc(hidden)]
pub struct SelectedEtsCompiledMatchSpec {
    vm: dreamvm_term::VmIdentityDomain,
    registry: std::sync::Weak<crate::ResidentEtsRegistry>,
    identity: dreamvm_term::Ref,
    program: Arc<SelectedTraceMatchProgram>,
}

impl SelectedEtsCompiledMatchSpec {
    /// Prepare a weakly recoverable table program in its creating VM.
    ///
    /// # Errors
    /// Reports refused recovery-observer capacity before publication.
    pub fn prepare_payload(
        registry: Arc<crate::ResidentEtsRegistry>,
        identity: dreamvm_term::Ref,
        program: Arc<SelectedTraceMatchProgram>,
    ) -> Result<Option<dreamvm_term::MagicPayload>, std::collections::TryReserveError> {
        if !program.is_ets_match_spec()
            || identity.local_parts(registry.identity_domain()).is_none()
        {
            return Ok(None);
        }
        let owner = Arc::new(Self {
            vm: registry.identity_domain().clone(),
            registry: Arc::downgrade(&registry),
            identity,
            program,
        });
        registry.publish_compiled_match_spec(&owner)?;
        Ok(Some(Self::payload(owner)))
    }

    /// Recover only the exact local payload in its original VM domain.
    /// The program borrows from the payload; clone its `Arc` while this borrow
    /// is live if retaining it beyond the payload access.
    #[must_use]
    pub fn from_reference<'payload>(
        vm: &dreamvm_term::VmIdentityDomain,
        identity: &dreamvm_term::Ref,
        payload: Option<&'payload dreamvm_term::MagicPayload>,
    ) -> Option<&'payload Arc<SelectedTraceMatchProgram>> {
        identity.local_parts(vm)?;
        let compiled = payload?.downcast_ref::<Self>()?;
        if compiled.vm.same_vm(vm) && compiled.identity == *identity {
            Some(&compiled.program)
        } else {
            None
        }
    }

    pub(crate) fn identity(&self) -> &dreamvm_term::Ref {
        &self.identity
    }

    pub(crate) fn payload(owner: Arc<Self>) -> dreamvm_term::MagicPayload {
        dreamvm_term::MagicPayload::with_save_hook(owner, save_compiled_match_spec)
    }
}

fn save_compiled_match_spec(
    opaque: &Arc<dyn std::any::Any + Send + Sync>,
    identity: &dreamvm_term::Ref,
) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
    let owner = Arc::clone(opaque)
        .downcast::<SelectedEtsCompiledMatchSpec>()
        .expect("compiled match-spec payload type is fixed");
    if owner.identity != *identity || identity.local_parts(&owner.vm).is_none() {
        return Err(dreamvm_term::MagicReferenceSaveError::IdentityMismatch);
    }
    owner
        .registry
        .upgrade()
        .ok_or(dreamvm_term::MagicReferenceSaveError::IdentityMismatch)?
        .validate_compiled_match_spec(&owner)
}

impl Drop for SelectedEtsCompiledMatchSpec {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.remove_compiled_match_spec(&self.identity);
        }
        // Program fields retire after the observer lock has been released.
    }
}

impl dreamvm_trace::registry::SelectedTraceMatchProgram for SelectedTraceMatchProgram {
    fn source_for_trace_info(&self) -> OwnedTerm {
        SelectedTraceMatchProgram::source_for_trace_info(self)
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

impl SelectedTraceMatchProgram {
    /// Depth captured when the trace pattern is compiled, as in OTP dmc_current_stacktrace.
    #[must_use]
    pub const fn backtrace_depth(&self) -> usize {
        self.backtrace_depth
    }

    /// Target-specific trace dialect used for validation.
    #[must_use]
    pub const fn target(&self) -> TraceMatchSpecTarget {
        self.target
    }

    /// Whether this program holds one ETS object pattern instead of a trace
    /// match-specification clause list.
    #[must_use]
    pub const fn is_ets_pattern(&self) -> bool {
        self.ets_pattern
    }

    /// Whether ordinary body expressions return a table predicate value.
    #[must_use]
    pub const fn is_ets_match_spec(&self) -> bool {
        self.ets_match_spec
    }

    /// Whether this compiled program proves replacement keys for this table.
    #[must_use]
    pub fn preserves_ets_replacement_key(&self, keypos: usize) -> bool {
        self.ets_replace_keypos == Some(keypos)
    }

    /// Clone the immutable source specifically for `trace_info` read-back.
    ///
    /// The clone is a deliberate shared backing owner. No raw source extractor
    /// or storage coordinate is exposed.
    pub fn source_for_trace_info(&self) -> OwnedTerm {
        self.original_source
            .as_ref()
            .unwrap_or(&self.source)
            .clone()
    }

    /// Exact syntax-node count covered by the compile admission bound.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Inspect rootless structural metadata for one qualified source node.
    #[must_use]
    pub fn program_node_shape(
        &self,
        node: SelectedTraceProgramNode,
    ) -> Option<SelectedTraceProgramNodeShape<'_>> {
        if node.program != self.identity {
            return None;
        }
        Some(match &self.nodes.get(node.ordinal as usize)?.kind {
            SourceNodeKind::Small(value) => SelectedTraceProgramNodeShape::Small(*value),
            SourceNodeKind::Atom(atom) => SelectedTraceProgramNodeShape::Atom(atom),
            SourceNodeKind::Nil => SelectedTraceProgramNodeShape::Nil,
            SourceNodeKind::Scalar(SourceScalarClass::Float) => {
                SelectedTraceProgramNodeShape::Float
            }
            SourceNodeKind::Scalar(SourceScalarClass::Reference) => {
                SelectedTraceProgramNodeShape::Reference
            }
            SourceNodeKind::Scalar(SourceScalarClass::Port) => SelectedTraceProgramNodeShape::Port,
            SourceNodeKind::Scalar(SourceScalarClass::Pid) => SelectedTraceProgramNodeShape::Pid,
            SourceNodeKind::BigInt { sign, limb_count } => SelectedTraceProgramNodeShape::BigInt {
                sign: *sign,
                limb_count: *limb_count,
            },
            SourceNodeKind::Binary { bit_len } => {
                SelectedTraceProgramNodeShape::Binary { bit_len: *bit_len }
            }
            SourceNodeKind::Tuple { arity } => {
                SelectedTraceProgramNodeShape::Tuple { arity: *arity }
            }
            SourceNodeKind::Cons => SelectedTraceProgramNodeShape::Cons,
            SourceNodeKind::Map { pair_count } => SelectedTraceProgramNodeShape::Map {
                pair_count: *pair_count,
            },
            SourceNodeKind::Fun(header) => SelectedTraceProgramNodeShape::Fun(header),
            SourceNodeKind::NativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => SelectedTraceProgramNodeShape::NativeRecord {
                module,
                name,
                is_exported: *is_exported,
                field_count: *field_count,
            },
        })
    }

    /// Read ordered-key classification facts for one qualified syntax node.
    ///
    /// The tuple contains `(has_variable, has_map)`. A fully bound key has no
    /// variable or map; a nonvariable root with variables below it is partly bound
    /// only when no map occurs, as in OTP's `key_boundness`. This accessor
    /// provides immutable syntax facts, never a resident root or storage locus.
    #[must_use]
    pub fn ordered_key_properties(&self, node: SelectedTraceProgramNode) -> Option<(bool, bool)> {
        if node.program != self.identity || !self.ets_ordered_bounds {
            return None;
        }
        let node = self.nodes.get(node.ordinal as usize)?;
        Some((node.ordered_variable, node.ordered_map))
    }

    /// Classify an endpoint atom with the table match compiler's grammar.
    /// This observes syntax only and grants no root or storage authority.
    #[doc(hidden)]
    #[must_use]
    pub fn ordered_endpoint_atom_is_variable(&self, name: &str) -> bool {
        name == "_" || matches!(parse_ets_dollar_var(name), Ok(Some(_)))
    }

    /// Open bounded syntax navigation for ordered table key analysis.
    /// The returned node identifies the immutable, validated clause list.
    #[must_use]
    pub fn ordered_clause_root(&self) -> Option<SelectedTraceProgramNode> {
        self.ets_ordered_bounds.then_some(SelectedTraceProgramNode {
            program: self.identity,
            ordinal: self.root.0,
        })
    }

    /// Begin a bounded clause walk using this program's original source.
    #[doc(hidden)]
    #[must_use]
    pub fn ordered_clause_source(&self) -> Option<SelectedTraceOrderedClauseSource> {
        let list = self.ordered_clause_root()?;
        matches!(
            self.program_node_shape(list)?,
            SelectedTraceProgramNodeShape::Cons
        )
        .then(|| SelectedTraceOrderedClauseSource {
            program: self.identity,
            list,
            source: self.source.clone(),
        })
    }

    /// Observe the current clause head through fixed qualified syntax edges.
    #[doc(hidden)]
    #[must_use]
    pub fn ordered_source_head(
        &self,
        source: &SelectedTraceOrderedClauseSource,
    ) -> Option<SelectedTraceProgramNode> {
        if source.program != self.identity || !self.ets_ordered_bounds {
            return None;
        }
        let mut list = self.ordered_children(source.list)?;
        let clause = self.ordered_next_child(&mut list)?;
        self.ordered_next_child(&mut self.ordered_children(clause)?)
    }

    /// Select the current head's key without traversing its descendants.
    #[doc(hidden)]
    pub fn ordered_source_key(
        &self,
        source: &SelectedTraceOrderedClauseSource,
        key: SelectedTraceProgramNode,
    ) -> Result<OwnedTerm, SelectedTraceMatchCompileRejection> {
        let head = self
            .ordered_source_head(source)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let (parent, ordinal) = self
            .program_node_parent_step(key)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        if parent != head {
            return Err(SelectedTraceMatchCompileRejection::SourceProjection);
        }
        let path = dreamvm_term::OwnedTermRolePath::root()
            .cons_head()
            .and_then(|path| path.tuple_field(0))
            .and_then(|path| path.tuple_field(ordinal as usize))
            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        Self::ordered_source_role(&source.source, path)
    }

    /// Prepare the next qualified source cell while preserving the current one.
    #[doc(hidden)]
    pub fn ordered_next_source(
        &self,
        source: &SelectedTraceOrderedClauseSource,
    ) -> Result<Option<SelectedTraceOrderedClauseSource>, SelectedTraceMatchCompileRejection> {
        if self.ordered_source_head(source).is_none() {
            return Err(SelectedTraceMatchCompileRejection::SourceProjection);
        }
        let mut children = self
            .ordered_children(source.list)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        self.ordered_next_child(&mut children)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let list = self
            .ordered_next_child(&mut children)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        match self.program_node_shape(list) {
            Some(SelectedTraceProgramNodeShape::Nil) => Ok(None),
            Some(SelectedTraceProgramNodeShape::Cons) => {
                let path = dreamvm_term::OwnedTermRolePath::root()
                    .cons_tail()
                    .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
                Ok(Some(SelectedTraceOrderedClauseSource {
                    program: self.identity,
                    list,
                    source: Self::ordered_source_role(&source.source, path)?,
                }))
            }
            _ => Err(SelectedTraceMatchCompileRejection::SourceProjection),
        }
    }

    fn ordered_source_role(
        source: &OwnedTerm,
        path: dreamvm_term::OwnedTermRolePath,
    ) -> Result<OwnedTerm, SelectedTraceMatchCompileRejection> {
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(1)
            .map_err(|_| SelectedTraceMatchCompileRejection::Storage)?;
        if paths.capacity() != 1 {
            return Err(SelectedTraceMatchCompileRejection::Storage);
        }
        paths.push(path);
        source
            .clone()
            .select_same_backing_roles(paths.into_boxed_slice())
            .map_err(|failure| match failure.rejection {
                dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                    SelectedTraceMatchCompileRejection::Storage
                }
                _ => SelectedTraceMatchCompileRejection::SourceProjection,
            })?
            .into_roles()
            .pop()
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)
    }

    /// Open an ordered child cursor without traversing the source graph.
    #[must_use]
    pub fn ordered_children(
        &self,
        node: SelectedTraceProgramNode,
    ) -> Option<SelectedTraceOrderedChildren> {
        if node.program != self.identity || !self.ets_ordered_bounds {
            return None;
        }
        Some(SelectedTraceOrderedChildren {
            program: self.identity,
            next: self.nodes.get(node.ordinal as usize)?.first_child,
        })
    }

    /// Observe at most one syntax edge in a program-qualified child cursor.
    /// A foreign cursor is rejected without advancing it.
    pub fn ordered_next_child(
        &self,
        cursor: &mut SelectedTraceOrderedChildren,
    ) -> Option<SelectedTraceProgramNode> {
        if cursor.program != self.identity || !self.ets_ordered_bounds {
            return None;
        }
        let edge = self.edges.get(cursor.next? as usize)?;
        cursor.next = edge.next;
        Some(SelectedTraceProgramNode {
            program: self.identity,
            ordinal: edge.child.0,
        })
    }

    /// Recover one rootless source role step for a qualified syntax node.
    /// The standalone ETS pattern source remains rooted by its process owner;
    /// this index supplies only child ordinals and never a storage address.
    #[must_use]
    pub fn program_node_parent_step(
        &self,
        node: SelectedTraceProgramNode,
    ) -> Option<(SelectedTraceProgramNode, u32)> {
        if node.program != self.identity {
            return None;
        }
        let child = self.nodes.get(node.ordinal as usize)?;
        Some((
            SelectedTraceProgramNode {
                program: self.identity,
                ordinal: child.parent?.0,
            },
            child.parent_child,
        ))
    }

    /// Retain a canonical detached object node without reconstructing payloads.
    /// Nested Store maps retain one opaque publication source.
    #[must_use]
    pub fn owned_object_node(&self, node: SelectedTraceProgramNode) -> Option<OwnedTermNodeSource> {
        if node.program != self.identity || !self.ets_object {
            return None;
        }
        self.ets_node_owners.get(node.ordinal as usize)?.clone()
    }

    pub(crate) fn node(&self, id: SourceNodeId) -> Option<&SourceNode> {
        self.nodes.get(id.0 as usize)
    }
}

/// One root role an upper trace site can re-resolve under each fresh lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum SelectedTraceInputRole {
    /// Call argument list, send pair, or receive event tuple matched by the head.
    MatchedObject,
    /// Running tracee pid used by `self/0` and implicit trace actions.
    SelfPid,
    /// Caller MFA used by the call-only `{caller}` action.
    CallerMfa,
    /// Current process backtrace used by `{process_dump}`.
    ProcessDump,
}

/// One rootless path step below an upper-retained trace input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum SelectedTraceInputPathStep {
    /// Positional tuple, cons, map-entry, or other semantic child.
    Child(u32),
    /// Value selected from a map by one program-owned ground key.
    MapValue(SelectedTraceProgramNode),
}

/// Opaque qualified program node used only by selected trace semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SelectedTraceProgramNode {
    pub(crate) program: u64,
    pub(crate) ordinal: u32,
}

/// One rootless cursor over immutable ordered-key syntax edges.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SelectedTraceOrderedChildren {
    program: u64,
    next: Option<u32>,
}

/// A program-qualified cursor over its original immutable clause-list source.
/// It carries no table version, resident word, or continuation authority.
#[doc(hidden)]
pub struct SelectedTraceOrderedClauseSource {
    program: u64,
    list: SelectedTraceProgramNode,
    source: OwnedTerm,
}

impl SelectedTraceOrderedClauseSource {
    /// Withdraw the original source role for retirement after the resident lease.
    pub fn into_source(self) -> OwnedTerm {
        self.source
    }
}

/// Opaque evaluator-owned input path identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SelectedTraceInputPathId {
    pub(crate) evaluation: u64,
    pub(crate) ordinal: u32,
}

/// Opaque evaluator-owned expression recipe identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SelectedTraceValueRecipeId {
    pub(crate) evaluation: u64,
    pub(crate) ordinal: u32,
}

/// Lexical shape returned without exposing a resident word or storage locus.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum SelectedTraceValueShape {
    /// A value outside the tuple, cons, and map families. This structural reply
    /// does not provide scalar type or value evidence for guards or equality.
    NonContainer,
    Small(i64),
    Atom(Atom),
    Nil,
    Float(u64),
    BigInt {
        sign: FragmentBigIntSign,
        limb_count: usize,
    },
    Reference(erly_symbols::Ref),
    Port(erly_symbols::Port),
    Pid(erly_symbols::Pid),
    Binary {
        bit_len: u64,
    },
    Tuple {
        arity: usize,
    },
    Cons,
    Map {
        pair_count: usize,
    },
    Fun {
        arity: u32,
    },
    NativeRecord {
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
    },
}

/// Borrowed structural metadata for one qualified program source node.
///
/// Large or identity-bearing literal payloads remain in the program backing
/// and are available only through [`SelectedTraceMatchProgram::literal_cursor`].
#[doc(hidden)]
pub enum SelectedTraceProgramNodeShape<'program> {
    Small(i64),
    Atom(&'program Atom),
    Nil,
    Float,
    BigInt {
        sign: FragmentBigIntSign,
        limb_count: usize,
    },
    Reference,
    Port,
    Pid,
    Binary {
        bit_len: u64,
    },
    Tuple {
        arity: usize,
    },
    Cons,
    Map {
        pair_count: usize,
    },
    Fun(&'program OwnedTermFunHeader),
    NativeRecord {
        module: &'program Atom,
        name: &'program Atom,
        is_exported: bool,
        field_count: usize,
    },
}

/// One resolved trace-flag action produced by destination-owned settlement.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceResolvedFlagAction {
    pub enable: bool,
    pub flags: u64,
    pub target_slot: Option<u32>,
}

/// Rootless body result after exact destination-owned expression settlement.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceBodyOutcome {
    pub emit: bool,
    pub result_slot: Option<u32>,
    pub return_trace: bool,
    pub exception_trace: bool,
    pub silent: Option<bool>,
    pub flag_actions: Box<[SelectedTraceResolvedFlagAction]>,
}

pub(crate) struct EventSlot(
    pub(crate) Option<OwnedTermBoundedVisitEvent>,
    pub(crate) Option<OwnedTermNodeSource>,
    pub(crate) bool,
);

impl OwnedTermBoundedVisitor for EventSlot {
    type Error = ();

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        if self.0.is_some() {
            return Err(());
        }
        self.0 = Some(event);
        Ok(())
    }

    fn retain_owned_nodes(&self) -> bool {
        self.2
    }

    fn visit_owned_node(&mut self, node: OwnedTermNodeSource) -> Result<(), Self::Error> {
        self.1 = Some(node);
        Ok(())
    }
}

/// Source-free capacity requested by a program-literal cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceProgramLiteralCapacity {
    /// Required total traversal-work slots.
    pub cursor_work: usize,
}

/// Why one qualified program literal could not be visited.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedTraceProgramLiteralRejection<VisitorError> {
    EmptyWorkBudget,
    Storage,
    SourceProjection,
    InvalidProgramNode,
    Visitor(VisitorError),
    Terminal,
}

/// Literal cursor failure plus exact charged work.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTraceProgramLiteralFailure<VisitorError> {
    pub rejection: SelectedTraceProgramLiteralRejection<VisitorError>,
    pub work_charged: usize,
}

/// Progress from one qualified, bounded program-literal visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceProgramLiteralProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: SelectedTraceProgramLiteralCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

/// Purpose-bound traversal of one literal node in a selected trace program.
///
/// The cursor owns one deliberate immutable clone of the program backing for
/// the duration of the visit. It exposes only the selected node's closed event
/// subtree and charges every skipped source event used to reach that ordinal.
#[doc(hidden)]
pub struct SelectedTraceProgramLiteralCursor {
    cursor: OwnedTermVisitCursor,
    event: EventSlot,
    target: u32,
    next_node: u32,
    open_containers: usize,
    streaming: bool,
    source_ready: bool,
    terminal: bool,
}

pub(crate) fn bounded_event_begins_node(event: &OwnedTermBoundedVisitEvent) -> bool {
    matches!(
        event,
        OwnedTermBoundedVisitEvent::Small(_)
            | OwnedTermBoundedVisitEvent::Atom(_)
            | OwnedTermBoundedVisitEvent::Nil
            | OwnedTermBoundedVisitEvent::Float(_)
            | OwnedTermBoundedVisitEvent::BeginBigInt { .. }
            | OwnedTermBoundedVisitEvent::Reference(_)
            | OwnedTermBoundedVisitEvent::Port(_)
            | OwnedTermBoundedVisitEvent::Pid(_)
            | OwnedTermBoundedVisitEvent::BeginBinary { .. }
            | OwnedTermBoundedVisitEvent::BeginTuple { .. }
            | OwnedTermBoundedVisitEvent::BeginCons
            | OwnedTermBoundedVisitEvent::BeginMap { .. }
            | OwnedTermBoundedVisitEvent::BeginFun(_)
            | OwnedTermBoundedVisitEvent::BeginNativeRecord { .. }
    )
}

fn bounded_event_begins_container(event: &OwnedTermBoundedVisitEvent) -> bool {
    matches!(
        event,
        OwnedTermBoundedVisitEvent::BeginBigInt { .. }
            | OwnedTermBoundedVisitEvent::BeginBinary { .. }
            | OwnedTermBoundedVisitEvent::BeginTuple { .. }
            | OwnedTermBoundedVisitEvent::BeginCons
            | OwnedTermBoundedVisitEvent::BeginMap { .. }
            | OwnedTermBoundedVisitEvent::BeginFun(_)
            | OwnedTermBoundedVisitEvent::BeginNativeRecord { .. }
    )
}

fn bounded_event_ends_container(event: &OwnedTermBoundedVisitEvent) -> bool {
    matches!(
        event,
        OwnedTermBoundedVisitEvent::End
            | OwnedTermBoundedVisitEvent::EndBigInt
            | OwnedTermBoundedVisitEvent::EndBinary
    )
}

impl SelectedTraceMatchProgram {
    /// Open a bounded cursor for one program-qualified literal node.
    ///
    /// The opaque node can only originate in this program's semantic
    /// operations or recipes. A foreign node ordinal is rejected before the
    /// immutable source is cloned.
    ///
    /// # Errors
    ///
    /// Rejects a node from another program or an absent node ordinal.
    pub fn literal_cursor(
        &self,
        node: SelectedTraceProgramNode,
    ) -> Result<SelectedTraceProgramLiteralCursor, SelectedTraceProgramLiteralRejection<()>> {
        if node.program != self.identity || self.nodes.get(node.ordinal as usize).is_none() {
            return Err(SelectedTraceProgramLiteralRejection::InvalidProgramNode);
        }
        Ok(SelectedTraceProgramLiteralCursor::from_source(
            self.source.clone(),
            node.ordinal,
        ))
    }
}

impl SelectedTraceProgramLiteralCursor {
    pub(crate) fn from_source(source: OwnedTerm, target: u32) -> Self {
        Self {
            cursor: OwnedTermVisitCursor::new(source),
            event: EventSlot(None, None, false),
            target,
            next_node: 0,
            open_containers: 0,
            streaming: false,
            source_ready: false,
            terminal: false,
        }
    }

    /// Grow traversal scratch without observing the retained source.
    ///
    /// # Errors
    ///
    /// Rejects a terminal cursor or shrinking capacity, and reports storage
    /// refusal without visiting the retained literal.
    pub fn reserve_capacity(
        &mut self,
        required: SelectedTraceProgramLiteralCapacity,
    ) -> Result<(), SelectedTraceProgramLiteralRejection<()>> {
        if self.terminal {
            return Err(SelectedTraceProgramLiteralRejection::Terminal);
        }
        self.cursor
            .reserve_work_capacity(required.cursor_work)
            .map_err(|rejection| match rejection {
                OwnedTermVisitCursorCapacityRejection::Storage => {
                    SelectedTraceProgramLiteralRejection::Storage
                }
                OwnedTermVisitCursorCapacityRejection::CapacityShrink
                | OwnedTermVisitCursorCapacityRejection::Terminal => {
                    SelectedTraceProgramLiteralRejection::Terminal
                }
            })
    }

    fn cursor_rejection<VisitorError>(
        rejection: OwnedTermVisitCursorRejection<()>,
    ) -> SelectedTraceProgramLiteralRejection<VisitorError> {
        match rejection {
            OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                SelectedTraceProgramLiteralRejection::EmptyWorkBudget
            }
            OwnedTermVisitCursorRejection::Storage => SelectedTraceProgramLiteralRejection::Storage,
            OwnedTermVisitCursorRejection::Projection
            | OwnedTermVisitCursorRejection::Resource
            | OwnedTermVisitCursorRejection::PrivateTerm
            | OwnedTermVisitCursorRejection::MagicReferenceSave(_)
            | OwnedTermVisitCursorRejection::Visitor(_) => {
                SelectedTraceProgramLiteralRejection::SourceProjection
            }
            OwnedTermVisitCursorRejection::Terminal => {
                SelectedTraceProgramLiteralRejection::Terminal
            }
        }
    }

    /// Resume the qualified literal visit under a positive work budget.
    ///
    /// # Errors
    ///
    /// Reports an empty budget, terminal cursor, source projection or storage
    /// failure, or visitor rejection, together with the work already charged.
    pub fn resume<Visitor>(
        &mut self,
        visitor: &mut Visitor,
        work_budget: usize,
    ) -> Result<
        SelectedTraceProgramLiteralProgress,
        SelectedTraceProgramLiteralFailure<Visitor::Error>,
    >
    where
        Visitor: OwnedTermBoundedVisitor,
    {
        if work_budget == 0 {
            self.terminal = true;
            return Err(SelectedTraceProgramLiteralFailure {
                rejection: SelectedTraceProgramLiteralRejection::EmptyWorkBudget,
                work_charged: 0,
            });
        }
        if self.terminal {
            return Err(SelectedTraceProgramLiteralFailure {
                rejection: SelectedTraceProgramLiteralRejection::Terminal,
                work_charged: 0,
            });
        }
        let mut work_charged = 0;
        loop {
            if let Some(event) = self.event.0.take() {
                if !self.streaming {
                    if bounded_event_begins_node(&event) {
                        let ordinal = self.next_node;
                        self.next_node = self.next_node.checked_add(1).ok_or_else(|| {
                            self.terminal = true;
                            SelectedTraceProgramLiteralFailure {
                                rejection: SelectedTraceProgramLiteralRejection::InvalidProgramNode,
                                work_charged,
                            }
                        })?;
                        if ordinal == self.target {
                            self.streaming = true;
                            self.open_containers =
                                usize::from(bounded_event_begins_container(&event));
                            let scalar = self.open_containers == 0;
                            if let Err(error) = visitor.visit(event) {
                                self.terminal = true;
                                return Err(SelectedTraceProgramLiteralFailure {
                                    rejection: SelectedTraceProgramLiteralRejection::Visitor(error),
                                    work_charged,
                                });
                            }
                            if scalar {
                                self.terminal = true;
                                return Ok(SelectedTraceProgramLiteralProgress::Ready {
                                    work_charged,
                                });
                            }
                        }
                    }
                } else {
                    if bounded_event_begins_node(&event) {
                        self.next_node = self.next_node.checked_add(1).ok_or_else(|| {
                            self.terminal = true;
                            SelectedTraceProgramLiteralFailure {
                                rejection: SelectedTraceProgramLiteralRejection::InvalidProgramNode,
                                work_charged,
                            }
                        })?;
                    }
                    if bounded_event_begins_container(&event) {
                        self.open_containers =
                            self.open_containers.checked_add(1).ok_or_else(|| {
                                self.terminal = true;
                                SelectedTraceProgramLiteralFailure {
                                    rejection:
                                        SelectedTraceProgramLiteralRejection::InvalidProgramNode,
                                    work_charged,
                                }
                            })?;
                    }
                    if bounded_event_ends_container(&event) {
                        self.open_containers =
                            self.open_containers.checked_sub(1).ok_or_else(|| {
                                self.terminal = true;
                                SelectedTraceProgramLiteralFailure {
                                    rejection:
                                        SelectedTraceProgramLiteralRejection::SourceProjection,
                                    work_charged,
                                }
                            })?;
                    }
                    let finished = self.open_containers == 0;
                    if let Err(error) = visitor.visit(event) {
                        self.terminal = true;
                        return Err(SelectedTraceProgramLiteralFailure {
                            rejection: SelectedTraceProgramLiteralRejection::Visitor(error),
                            work_charged,
                        });
                    }
                    if finished {
                        self.terminal = true;
                        return Ok(SelectedTraceProgramLiteralProgress::Ready { work_charged });
                    }
                }
                continue;
            }

            if self.source_ready {
                self.terminal = true;
                return Err(SelectedTraceProgramLiteralFailure {
                    rejection: SelectedTraceProgramLiteralRejection::InvalidProgramNode,
                    work_charged,
                });
            }
            if work_charged >= work_budget {
                return Ok(SelectedTraceProgramLiteralProgress::Pending { work_charged });
            }
            match self.cursor.resume(&mut self.event, 1) {
                Ok(OwnedTermVisitCursorProgress::Pending {
                    work_charged: cursor_work,
                }) => work_charged += cursor_work,
                Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                    work_charged: cursor_work,
                    required,
                }) => {
                    work_charged += cursor_work;
                    return Ok(SelectedTraceProgramLiteralProgress::NeedCapacity {
                        work_charged,
                        required: SelectedTraceProgramLiteralCapacity {
                            cursor_work: required,
                        },
                    });
                }
                Ok(OwnedTermVisitCursorProgress::Ready {
                    work_charged: cursor_work,
                }) => {
                    work_charged += cursor_work;
                    self.source_ready = true;
                }
                Err(failure) => {
                    self.terminal = true;
                    return Err(SelectedTraceProgramLiteralFailure {
                        rejection: Self::cursor_rejection(failure.rejection),
                        work_charged: work_charged + failure.work_charged,
                    });
                }
            }
        }
    }
}

pub(crate) struct SourceIndexBuilder {
    pub(crate) nodes: Vec<SourceNode>,
    pub(crate) edges: Vec<SourceEdge>,
    pub(crate) frames: Vec<SourceFrame>,
    pub(crate) root: Option<SourceNodeId>,
    pub(crate) event_index: usize,
}

impl SourceIndexBuilder {
    pub(crate) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            frames: Vec::new(),
            root: None,
            event_index: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.nodes.clear();
        self.edges.clear();
        self.frames.clear();
        self.root = None;
        self.event_index = 0;
    }

    pub(crate) fn capacity(&self) -> SelectedTraceMatchCompileCapacity {
        SelectedTraceMatchCompileCapacity {
            cursor_work: 0,
            nodes: self.nodes.capacity(),
            edges: self.edges.capacity(),
            frames: self.frames.capacity(),
            validation_tasks: 0,
            variables: 0,
        }
    }

    pub(crate) fn reserve(
        &mut self,
        required: SelectedTraceMatchCompileCapacity,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        reserve_vec(&mut self.nodes, required.nodes)?;
        reserve_vec(&mut self.edges, required.edges)?;
        reserve_vec(&mut self.frames, required.frames)?;
        Ok(())
    }

    pub(crate) fn required_for(
        &self,
        event: &OwnedTermBoundedVisitEvent,
    ) -> SelectedTraceMatchCompileCapacity {
        let mut required = self.capacity();
        let begins_node = matches!(
            event,
            OwnedTermBoundedVisitEvent::Small(_)
                | OwnedTermBoundedVisitEvent::Atom(_)
                | OwnedTermBoundedVisitEvent::Nil
                | OwnedTermBoundedVisitEvent::Float(_)
                | OwnedTermBoundedVisitEvent::BeginBigInt { .. }
                | OwnedTermBoundedVisitEvent::Reference(_)
                | OwnedTermBoundedVisitEvent::Port(_)
                | OwnedTermBoundedVisitEvent::Pid(_)
                | OwnedTermBoundedVisitEvent::BeginBinary { .. }
                | OwnedTermBoundedVisitEvent::BeginTuple { .. }
                | OwnedTermBoundedVisitEvent::BeginCons
                | OwnedTermBoundedVisitEvent::BeginMap { .. }
                | OwnedTermBoundedVisitEvent::BeginFun(_)
                | OwnedTermBoundedVisitEvent::BeginNativeRecord { .. }
        );
        let begins_frame = matches!(
            event,
            OwnedTermBoundedVisitEvent::BeginBigInt { .. }
                | OwnedTermBoundedVisitEvent::BeginBinary { .. }
                | OwnedTermBoundedVisitEvent::BeginTuple { .. }
                | OwnedTermBoundedVisitEvent::BeginCons
                | OwnedTermBoundedVisitEvent::BeginMap { .. }
                | OwnedTermBoundedVisitEvent::BeginFun(_)
                | OwnedTermBoundedVisitEvent::BeginNativeRecord { .. }
        );
        let completes_node = begins_node && !begins_frame
            || matches!(
                event,
                OwnedTermBoundedVisitEvent::End
                    | OwnedTermBoundedVisitEvent::EndBigInt
                    | OwnedTermBoundedVisitEvent::EndBinary
            );
        if begins_node {
            required.nodes = self.nodes.len().saturating_add(1);
        }
        if begins_frame {
            required.frames = self.frames.len().saturating_add(1);
        }
        if completes_node && !self.frames.is_empty() {
            let completes_current_frame = matches!(
                event,
                OwnedTermBoundedVisitEvent::End
                    | OwnedTermBoundedVisitEvent::EndBigInt
                    | OwnedTermBoundedVisitEvent::EndBinary
            );
            let has_parent = self.frames.len() > usize::from(completes_current_frame);
            if has_parent {
                required.edges = self.edges.len().saturating_add(1);
            }
        }
        required
    }

    pub(crate) fn has_capacity(&self, required: SelectedTraceMatchCompileCapacity) -> bool {
        self.nodes.capacity() >= required.nodes
            && self.edges.capacity() >= required.edges
            && self.frames.capacity() >= required.frames
    }

    fn push_node(
        &mut self,
        kind: SourceNodeKind,
    ) -> Result<SourceNodeId, SelectedTraceMatchCompileRejection> {
        if self.nodes.len() >= MAX_SELECTED_TRACE_PATTERN_NODES {
            return Err(SelectedTraceMatchCompileRejection::SystemLimit);
        }
        let ordinal = u32::try_from(self.nodes.len())
            .map_err(|_| SelectedTraceMatchCompileRejection::SystemLimit)?;
        self.nodes.push(SourceNode {
            kind,
            parent: None,
            parent_child: 0,
            event_start: self.event_index,
            event_end: 0,
            first_child: None,
            last_child: None,
            pattern_opcode: None,
            expression_opcode: None,
            ordered_variable: false,
            ordered_map: false,
        });
        Ok(SourceNodeId(ordinal))
    }

    fn attach_complete(
        &mut self,
        node: SourceNodeId,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.nodes
            .get_mut(node.0 as usize)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
            .event_end = self
            .event_index
            .checked_add(1)
            .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
        let Some(parent) = self.frames.last_mut() else {
            if self.root.replace(node).is_some() {
                return Err(SelectedTraceMatchCompileRejection::Invalid(
                    "owned source contains more than one root value",
                ));
            }
            return Ok(());
        };
        let edge_id = u32::try_from(self.edges.len())
            .map_err(|_| SelectedTraceMatchCompileRejection::SystemLimit)?;
        self.edges.push(SourceEdge {
            child: node,
            next: None,
        });
        let child_index = u32::try_from(parent.visited_children)
            .map_err(|_| SelectedTraceMatchCompileRejection::SystemLimit)?;
        let child_node = self
            .nodes
            .get_mut(node.0 as usize)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        child_node.parent = Some(parent.node);
        child_node.parent_child = child_index;
        let parent_node = self
            .nodes
            .get_mut(parent.node.0 as usize)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        if let Some(last) = parent_node.last_child {
            self.edges
                .get_mut(last as usize)
                .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?
                .next = Some(edge_id);
        } else {
            parent_node.first_child = Some(edge_id);
        }
        parent_node.last_child = Some(edge_id);
        parent.visited_children = parent
            .visited_children
            .checked_add(1)
            .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
        if parent.visited_children > parent.expected_children {
            return Err(SelectedTraceMatchCompileRejection::SourceProjection);
        }
        Ok(())
    }

    fn begin(
        &mut self,
        kind: SourceNodeKind,
        expected_children: usize,
        frame_kind: SourceFrameKind,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        let node = self.push_node(kind)?;
        self.frames.push(SourceFrame {
            node,
            expected_children,
            visited_children: 0,
            kind: frame_kind,
        });
        Ok(())
    }

    fn finish(
        &mut self,
        expected_kind: fn(SourceFrameKind) -> bool,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        let frame = self
            .frames
            .pop()
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        if !expected_kind(frame.kind) || frame.visited_children != frame.expected_children {
            return Err(SelectedTraceMatchCompileRejection::SourceProjection);
        }
        self.attach_complete(frame.node)
    }

    pub(crate) fn process(
        &mut self,
        event: &OwnedTermBoundedVisitEvent,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        self.process_event(event)?;
        self.event_index = self
            .event_index
            .checked_add(1)
            .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
        Ok(())
    }

    fn process_event(
        &mut self,
        event: &OwnedTermBoundedVisitEvent,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        match event {
            OwnedTermBoundedVisitEvent::Resource => {
                Err(SelectedTraceMatchCompileRejection::SourceProjection)
            }
            OwnedTermBoundedVisitEvent::Small(value) => {
                let node = self.push_node(SourceNodeKind::Small(*value))?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::Atom(atom) => {
                let node = self.push_node(SourceNodeKind::Atom(atom.clone()))?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::Nil => {
                let node = self.push_node(SourceNodeKind::Nil)?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::Float(_) => {
                let node = self.push_node(SourceNodeKind::Scalar(SourceScalarClass::Float))?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => self.begin(
                SourceNodeKind::BigInt {
                    sign: *sign,
                    limb_count: *limb_count,
                },
                0,
                SourceFrameKind::BigInt {
                    expected_limbs: *limb_count,
                    visited_limbs: 0,
                },
            ),
            OwnedTermBoundedVisitEvent::BigIntLimb(_) => {
                let Some(frame) = self.frames.last_mut() else {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                };
                let SourceFrameKind::BigInt {
                    expected_limbs,
                    visited_limbs,
                } = &mut frame.kind
                else {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                };
                *visited_limbs = visited_limbs
                    .checked_add(1)
                    .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
                if *visited_limbs > *expected_limbs {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                }
                Ok(())
            }
            OwnedTermBoundedVisitEvent::EndBigInt => self.finish(|kind| {
                matches!(
                    kind,
                    SourceFrameKind::BigInt {
                        expected_limbs,
                        visited_limbs,
                    } if expected_limbs == visited_limbs
                )
            }),
            OwnedTermBoundedVisitEvent::Reference(_) => {
                let node = self.push_node(SourceNodeKind::Scalar(SourceScalarClass::Reference))?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::Port(_) => {
                let node = self.push_node(SourceNodeKind::Scalar(SourceScalarClass::Port))?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::Pid(_) => {
                let node = self.push_node(SourceNodeKind::Scalar(SourceScalarClass::Pid))?;
                self.attach_complete(node)
            }
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => self.begin(
                SourceNodeKind::Binary { bit_len: *bit_len },
                0,
                SourceFrameKind::Binary {
                    expected_bits: *bit_len,
                    visited_bits: 0,
                },
            ),
            OwnedTermBoundedVisitEvent::BinaryChunk { width, .. } => {
                let Some(frame) = self.frames.last_mut() else {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                };
                let SourceFrameKind::Binary {
                    expected_bits,
                    visited_bits,
                } = &mut frame.kind
                else {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                };
                *visited_bits = visited_bits
                    .checked_add(u64::from(*width))
                    .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
                if *visited_bits > *expected_bits {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                }
                Ok(())
            }
            OwnedTermBoundedVisitEvent::EndBinary => self.finish(|kind| {
                matches!(
                    kind,
                    SourceFrameKind::Binary {
                        expected_bits,
                        visited_bits,
                    } if expected_bits == visited_bits
                )
            }),
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => self.begin(
                SourceNodeKind::Tuple { arity: *arity },
                *arity,
                SourceFrameKind::Compound,
            ),
            OwnedTermBoundedVisitEvent::BeginCons => {
                self.begin(SourceNodeKind::Cons, 2, SourceFrameKind::Compound)
            }
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => {
                let children = pair_count
                    .checked_mul(2)
                    .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
                self.begin(
                    SourceNodeKind::Map {
                        pair_count: *pair_count,
                    },
                    children,
                    SourceFrameKind::Compound,
                )
            }
            OwnedTermBoundedVisitEvent::BeginFun(header) => {
                let count = header.env_len;
                self.begin(
                    SourceNodeKind::Fun(OwnedTermFunHeader {
                        kind: header.kind,
                        module: header.module.clone(),
                        function: header.function.clone(),
                        arity: header.arity,
                        fun_label: header.fun_label,
                        index: header.index,
                        old_index: header.old_index,
                        old_uniq: header.old_uniq,
                        new_uniq: header.new_uniq,
                        creator: header.creator.clone(),
                        env_len: header.env_len,
                    }),
                    count,
                    SourceFrameKind::Compound,
                )
            }
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => self.begin(
                SourceNodeKind::NativeRecord {
                    module: module.clone(),
                    name: name.clone(),
                    is_exported: *is_exported,
                    field_count: *field_count,
                },
                *field_count,
                SourceFrameKind::NativeRecord {
                    expected_fields: *field_count,
                    visited_fields: 0,
                },
            ),
            OwnedTermBoundedVisitEvent::NativeRecordField { .. } => {
                let Some(frame) = self.frames.last_mut() else {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                };
                let SourceFrameKind::NativeRecord {
                    expected_fields,
                    visited_fields,
                } = &mut frame.kind
                else {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                };
                if frame.visited_children != 0 {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                }
                *visited_fields = visited_fields
                    .checked_add(1)
                    .ok_or(SelectedTraceMatchCompileRejection::SystemLimit)?;
                if *visited_fields > *expected_fields {
                    return Err(SelectedTraceMatchCompileRejection::SourceProjection);
                }
                Ok(())
            }
            OwnedTermBoundedVisitEvent::NativeRecordValue { .. } => Ok(()),
            OwnedTermBoundedVisitEvent::End => self.finish(|kind| match kind {
                SourceFrameKind::Compound => true,
                SourceFrameKind::NativeRecord {
                    expected_fields,
                    visited_fields,
                } => expected_fields == visited_fields,
                SourceFrameKind::BigInt { .. } | SourceFrameKind::Binary { .. } => false,
            }),
        }
    }

    pub(crate) fn node(&self, id: SourceNodeId) -> Option<&SourceNode> {
        self.nodes.get(id.0 as usize)
    }

    pub(crate) fn edge(&self, id: u32) -> Option<&SourceEdge> {
        self.edges.get(id as usize)
    }

    pub(crate) fn two_children(
        &self,
        id: SourceNodeId,
    ) -> Result<(SourceNodeId, SourceNodeId), SelectedTraceMatchCompileRejection> {
        let node = self
            .node(id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let first_id = node
            .first_child
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let first = self
            .edge(first_id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let second_id = first
            .next
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let second = self
            .edge(second_id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        if second.next.is_some() {
            return Err(SelectedTraceMatchCompileRejection::SourceProjection);
        }
        Ok((first.child, second.child))
    }

    pub(crate) fn three_children(
        &self,
        id: SourceNodeId,
    ) -> Result<(SourceNodeId, SourceNodeId, SourceNodeId), SelectedTraceMatchCompileRejection>
    {
        let node = self
            .node(id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let first_id = node
            .first_child
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let first = self
            .edge(first_id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let second_id = first
            .next
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let second = self
            .edge(second_id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let third_id = second
            .next
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        let third = self
            .edge(third_id)
            .ok_or(SelectedTraceMatchCompileRejection::SourceProjection)?;
        if third.next.is_some() {
            return Err(SelectedTraceMatchCompileRejection::SourceProjection);
        }
        Ok((first.child, second.child, third.child))
    }
}

pub(crate) fn reserve_vec<T>(
    values: &mut Vec<T>,
    required: usize,
) -> Result<(), SelectedTraceMatchCompileRejection> {
    if values.capacity() >= required {
        return Ok(());
    }
    values
        .try_reserve_exact(required - values.len())
        .map_err(|_| SelectedTraceMatchCompileRejection::Storage)
}

pub(crate) fn parse_dollar_var(
    name: &str,
) -> Result<Option<u32>, SelectedTraceMatchCompileRejection> {
    parse_ets_dollar_var(name)
}

// OTP erl_db_util.c::db_is_variable accumulates labels in a C int. The pinned
// oracle observes wrapping arithmetic; a negative final value is a literal.
// ETS slots follow numeric label order without allocating through that label.
pub(crate) fn parse_ets_dollar_var(
    name: &str,
) -> Result<Option<u32>, SelectedTraceMatchCompileRejection> {
    let Some(digits) = name.strip_prefix('$') else {
        return Ok(None);
    };
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return Ok(None);
    }
    let variable = digits.bytes().fold(0i32, |value, digit| {
        value.wrapping_mul(10).wrapping_add(i32::from(digit - b'0'))
    });
    Ok((variable >= 0).then_some(variable as u32))
}

/// OTP checks only the map key itself for match-variable syntax before
/// copying the complete key as a literal. Do not apply the selected variable
/// slot bound to a nested atom inside that literal key.
pub(crate) fn otp_map_key_is_variable(name: &str) -> bool {
    matches!(parse_ets_dollar_var(name), Ok(Some(_)))
}

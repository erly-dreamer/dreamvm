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
    FragmentBigIntSign, OwnedTerm, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
    OwnedTermFunHeader, OwnedTermNodeSource, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use erly_symbols::Atom;

#[path = "selected_source_normalization.rs"]
mod selected_source_normalization;
use selected_source_normalization::{SourceNormalization, SourceNormalizationProgress};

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
static NEXT_SELECTED_TRACE_EVALUATION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SourceNodeId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceScalarClass {
    Float,
    Reference,
    Port,
    Pid,
}

enum SourceNodeKind {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedTracePatternOpcode {
    Wildcard,
    Bind(u32),
    Literal,
    Tuple,
    Cons,
    MapSubset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedTraceExpressionOpcode {
    MatchedObject,
    AllVariables,
    Variable(u32),
    Literal,
    TupleConstructor { tuple: SourceNodeId },
    Cons,
    MapConstructor,
    Call(SelectedTraceCallOpcode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceCallOpcode {
    Constant,
    Element,
    Add,
    Subtract,
    Multiply,
    FloatDivide,
    IntegerDivide,
    Remainder,
    UnaryPlus,
    UnaryMinus,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    BitShiftLeft,
    BitShiftRight,
    Absolute,
    Float,
    Round,
    Truncate,
    Ceiling,
    Floor,
    Head,
    Tail,
    Length,
    Size,
    TupleSize,
    ByteSize,
    BitSize,
    MapSize,
    MapGet,
    NodeSelf,
    Node,
    SelfPid,
    Minimum,
    Maximum,
    BinaryPart2,
    BinaryPart3,
    AndAlso,
    OrElse,
    Equal,
    NotEqual,
    ExactEqual,
    ExactNotEqual,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    IsInteger,
    IsIntegerRange,
    IsAtom,
    IsBitstring,
    IsFloat,
    IsList,
    IsTuple,
    IsBinary,
    IsPid,
    IsNumber,
    IsReference,
    IsPort,
    IsFunction,
    IsFunctionArity,
    IsRecord,
    IsMap,
    IsMapKey,
    IsBoolean,
    Not,
    And,
    Or,
    Xor,
    GetTraceControlWord,
    SetTraceControlWord,
    Message,
    IsSequentialTrace,
    SetSequentialTraceToken,
    GetSequentialTraceToken,
    ReturnTrace,
    ExceptionTrace,
    Display,
    Silent,
    EnableTrace,
    EnableTraceFor,
    DisableTrace,
    DisableTraceFor,
    Trace,
    TraceFor,
    Caller,
    CallerLine,
    CurrentStacktrace,
    ProcessDump,
}

impl SelectedTraceCallOpcode {
    /// Return the canonical operator spelling selected by the validated catalog.
    #[must_use]
    pub const fn operator_name(self) -> &'static str {
        match self {
            Self::Constant => "const",
            Self::Element => "element",
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::FloatDivide => "/",
            Self::IntegerDivide => "div",
            Self::Remainder => "rem",
            Self::UnaryPlus => "+",
            Self::UnaryMinus => "-",
            Self::BitAnd => "band",
            Self::BitOr => "bor",
            Self::BitXor => "bxor",
            Self::BitNot => "bnot",
            Self::BitShiftLeft => "bsl",
            Self::BitShiftRight => "bsr",
            Self::Absolute => "abs",
            Self::Float => "float",
            Self::Round => "round",
            Self::Truncate => "trunc",
            Self::Ceiling => "ceil",
            Self::Floor => "floor",
            Self::Head => "hd",
            Self::Tail => "tl",
            Self::Length => "length",
            Self::Size => "size",
            Self::TupleSize => "tuple_size",
            Self::ByteSize => "byte_size",
            Self::BitSize => "bit_size",
            Self::MapSize => "map_size",
            Self::MapGet => "map_get",
            Self::NodeSelf => "node",
            Self::Node => "node",
            Self::SelfPid => "self",
            Self::Minimum => "min",
            Self::Maximum => "max",
            Self::BinaryPart2 => "binary_part",
            Self::BinaryPart3 => "binary_part",
            Self::AndAlso => "andalso",
            Self::OrElse => "orelse",
            Self::Equal => "==",
            Self::NotEqual => "/=",
            Self::ExactEqual => "=:=",
            Self::ExactNotEqual => "=/=",
            Self::Less => "<",
            Self::Greater => ">",
            Self::LessEqual => "=<",
            Self::GreaterEqual => ">=",
            Self::IsInteger => "is_integer",
            Self::IsIntegerRange => "is_integer",
            Self::IsAtom => "is_atom",
            Self::IsBitstring => "is_bitstring",
            Self::IsFloat => "is_float",
            Self::IsList => "is_list",
            Self::IsTuple => "is_tuple",
            Self::IsBinary => "is_binary",
            Self::IsPid => "is_pid",
            Self::IsNumber => "is_number",
            Self::IsReference => "is_reference",
            Self::IsPort => "is_port",
            Self::IsFunction => "is_function",
            Self::IsFunctionArity => "is_function",
            Self::IsRecord => "is_record",
            Self::IsMap => "is_map",
            Self::IsMapKey => "is_map_key",
            Self::IsBoolean => "is_boolean",
            Self::Not => "not",
            Self::And => "and",
            Self::Or => "or",
            Self::Xor => "xor",
            Self::GetTraceControlWord => "get_tcw",
            Self::SetTraceControlWord => "set_tcw",
            Self::Message => "message",
            Self::IsSequentialTrace => "is_seq_trace",
            Self::SetSequentialTraceToken => "set_seq_token",
            Self::GetSequentialTraceToken => "get_seq_token",
            Self::ReturnTrace => "return_trace",
            Self::ExceptionTrace => "exception_trace",
            Self::Display => "display",
            Self::Silent => "silent",
            Self::EnableTrace => "enable_trace",
            Self::EnableTraceFor => "enable_trace",
            Self::DisableTrace => "disable_trace",
            Self::DisableTraceFor => "disable_trace",
            Self::Trace => "trace",
            Self::TraceFor => "trace",
            Self::Caller => "caller",
            Self::CallerLine => "caller_line",
            Self::CurrentStacktrace => "current_stacktrace",
            Self::ProcessDump => "process_dump",
        }
    }
}

struct SourceNode {
    kind: SourceNodeKind,
    parent: Option<SourceNodeId>,
    parent_child: u32,
    event_start: usize,
    event_end: usize,
    first_child: Option<u32>,
    last_child: Option<u32>,
    pattern_opcode: Option<SelectedTracePatternOpcode>,
    expression_opcode: Option<SelectedTraceExpressionOpcode>,
    ordered_variable: bool,
    ordered_map: bool,
}

#[derive(Clone, Copy, Debug)]
struct SourceEdge {
    child: SourceNodeId,
    next: Option<u32>,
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
struct SourceFrame {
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
    identity: u64,
    source: OwnedTerm,
    original_source: Option<OwnedTerm>,
    target: TraceMatchSpecTarget,
    backtrace_depth: usize,
    nodes: Vec<SourceNode>,
    edges: Vec<SourceEdge>,
    root: SourceNodeId,
    variable_slots: usize,
    variable_labels: Vec<u32>,
    ets_pattern: bool,
    ets_object: bool,
    ets_match_spec: bool,
    ets_replace_keypos: Option<usize>,
    ets_ordered_bounds: bool,
    ets_events: Option<Vec<OwnedTermBoundedVisitEvent>>,
    ets_node_owners: Vec<Option<OwnedTermNodeSource>>,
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

    fn node(&self, id: SourceNodeId) -> Option<&SourceNode> {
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
    program: u64,
    ordinal: u32,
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
    evaluation: u64,
    ordinal: u32,
}

/// Opaque evaluator-owned expression recipe identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SelectedTraceValueRecipeId {
    evaluation: u64,
    ordinal: u32,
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

struct EventSlot(
    Option<OwnedTermBoundedVisitEvent>,
    Option<OwnedTermNodeSource>,
    bool,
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

fn bounded_event_begins_node(event: &OwnedTermBoundedVisitEvent) -> bool {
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
    fn from_source(source: OwnedTerm, target: u32) -> Self {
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

struct SourceIndexBuilder {
    nodes: Vec<SourceNode>,
    edges: Vec<SourceEdge>,
    frames: Vec<SourceFrame>,
    root: Option<SourceNodeId>,
    event_index: usize,
}

impl SourceIndexBuilder {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            frames: Vec::new(),
            root: None,
            event_index: 0,
        }
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.edges.clear();
        self.frames.clear();
        self.root = None;
        self.event_index = 0;
    }

    fn capacity(&self) -> SelectedTraceMatchCompileCapacity {
        SelectedTraceMatchCompileCapacity {
            cursor_work: 0,
            nodes: self.nodes.capacity(),
            edges: self.edges.capacity(),
            frames: self.frames.capacity(),
            validation_tasks: 0,
            variables: 0,
        }
    }

    fn reserve(
        &mut self,
        required: SelectedTraceMatchCompileCapacity,
    ) -> Result<(), SelectedTraceMatchCompileRejection> {
        reserve_vec(&mut self.nodes, required.nodes)?;
        reserve_vec(&mut self.edges, required.edges)?;
        reserve_vec(&mut self.frames, required.frames)?;
        Ok(())
    }

    fn required_for(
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

    fn has_capacity(&self, required: SelectedTraceMatchCompileCapacity) -> bool {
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

    fn process(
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

    fn node(&self, id: SourceNodeId) -> Option<&SourceNode> {
        self.nodes.get(id.0 as usize)
    }

    fn edge(&self, id: u32) -> Option<&SourceEdge> {
        self.edges.get(id as usize)
    }

    fn two_children(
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

    fn three_children(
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

fn reserve_vec<T>(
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

fn parse_dollar_var(name: &str) -> Result<Option<u32>, SelectedTraceMatchCompileRejection> {
    parse_ets_dollar_var(name)
}

// OTP erl_db_util.c::db_is_variable accumulates labels in a C int. The pinned
// oracle observes wrapping arithmetic; a negative final value is a literal.
// ETS slots follow numeric label order without allocating through that label.
pub(super) fn parse_ets_dollar_var(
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
fn otp_map_key_is_variable(name: &str) -> bool {
    matches!(parse_ets_dollar_var(name), Ok(Some(_)))
}

fn selected_trace_call_opcode(
    operator: &str,
    argument_count: usize,
    target: TraceMatchSpecTarget,
) -> Option<SelectedTraceCallOpcode> {
    use SelectedTraceCallOpcode as Opcode;

    let opcode = match (operator, argument_count) {
        ("const", 1) => Opcode::Constant,
        ("element", 2) => Opcode::Element,
        ("+", 2) => Opcode::Add,
        ("-", 2) => Opcode::Subtract,
        ("*", 2) => Opcode::Multiply,
        ("/", 2) => Opcode::FloatDivide,
        ("div", 2) => Opcode::IntegerDivide,
        ("rem", 2) => Opcode::Remainder,
        ("+", 1) => Opcode::UnaryPlus,
        ("-", 1) => Opcode::UnaryMinus,
        ("band", 2) => Opcode::BitAnd,
        ("bor", 2) => Opcode::BitOr,
        ("bxor", 2) => Opcode::BitXor,
        ("bnot", 1) => Opcode::BitNot,
        ("bsl", 2) => Opcode::BitShiftLeft,
        ("bsr", 2) => Opcode::BitShiftRight,
        ("abs", 1) => Opcode::Absolute,
        ("float", 1) => Opcode::Float,
        ("round", 1) => Opcode::Round,
        ("trunc", 1) => Opcode::Truncate,
        ("ceil", 1) => Opcode::Ceiling,
        ("floor", 1) => Opcode::Floor,
        ("hd", 1) => Opcode::Head,
        ("tl", 1) => Opcode::Tail,
        ("length", 1) => Opcode::Length,
        ("size", 1) => Opcode::Size,
        ("tuple_size", 1) => Opcode::TupleSize,
        ("byte_size", 1) => Opcode::ByteSize,
        ("bit_size", 1) => Opcode::BitSize,
        ("map_size", 1) => Opcode::MapSize,
        ("map_get", 2) => Opcode::MapGet,
        ("node", 0) => Opcode::NodeSelf,
        ("node", 1) => Opcode::Node,
        ("self", 0) => Opcode::SelfPid,
        ("min", 2) => Opcode::Minimum,
        ("max", 2) => Opcode::Maximum,
        ("binary_part", 2) => Opcode::BinaryPart2,
        ("binary_part", 3) => Opcode::BinaryPart3,
        ("andalso" | "andthen", count) if count >= 1 => Opcode::AndAlso,
        ("orelse", count) if count >= 1 => Opcode::OrElse,
        ("==", 2) => Opcode::Equal,
        ("/=", 2) => Opcode::NotEqual,
        ("=:=", 2) => Opcode::ExactEqual,
        ("=/=", 2) => Opcode::ExactNotEqual,
        ("<", 2) => Opcode::Less,
        (">", 2) => Opcode::Greater,
        ("=<", 2) => Opcode::LessEqual,
        (">=", 2) => Opcode::GreaterEqual,
        ("is_integer", 1) => Opcode::IsInteger,
        ("is_integer", 3) => Opcode::IsIntegerRange,
        ("is_atom", 1) => Opcode::IsAtom,
        ("is_bitstring", 1) => Opcode::IsBitstring,
        ("is_float", 1) => Opcode::IsFloat,
        ("is_list", 1) => Opcode::IsList,
        ("is_tuple", 1) => Opcode::IsTuple,
        ("is_binary", 1) => Opcode::IsBinary,
        ("is_pid", 1) => Opcode::IsPid,
        ("is_number", 1) => Opcode::IsNumber,
        ("is_reference", 1) => Opcode::IsReference,
        ("is_port", 1) => Opcode::IsPort,
        ("is_function", 1) => Opcode::IsFunction,
        ("is_function", 2) => Opcode::IsFunctionArity,
        ("is_record", 3) => Opcode::IsRecord,
        ("is_map", 1) => Opcode::IsMap,
        ("is_map_key", 2) => Opcode::IsMapKey,
        ("is_boolean", 1) => Opcode::IsBoolean,
        ("not", 1) => Opcode::Not,
        ("and", count) if count >= 1 => Opcode::And,
        ("or", count) if count >= 1 => Opcode::Or,
        ("xor", 2) => Opcode::Xor,
        ("get_tcw", 0) => Opcode::GetTraceControlWord,
        ("set_tcw", 1) => Opcode::SetTraceControlWord,
        ("message", 1) => Opcode::Message,
        ("is_seq_trace", 0)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::IsSequentialTrace
        }
        ("set_seq_token", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::SetSequentialTraceToken
        }
        ("get_seq_token", 0)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::GetSequentialTraceToken
        }
        ("return_trace", 0) => Opcode::ReturnTrace,
        ("exception_trace", 0) => Opcode::ExceptionTrace,
        ("display", 1) => Opcode::Display,
        ("silent", 1)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::Silent
        }
        ("enable_trace", 1)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::EnableTrace
        }
        ("enable_trace", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::EnableTraceFor
        }
        ("disable_trace", 1)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::DisableTrace
        }
        ("disable_trace", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::DisableTraceFor
        }
        ("trace", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::Trace
        }
        ("trace", 3)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::TraceFor
        }
        ("caller", 0) if target == TraceMatchSpecTarget::Call => Opcode::Caller,
        ("caller_line", 0) if target == TraceMatchSpecTarget::Call => Opcode::CallerLine,
        ("current_stacktrace", 0 | 1) if target == TraceMatchSpecTarget::Call => {
            Opcode::CurrentStacktrace
        }
        ("process_dump", 0)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::ProcessDump
        }
        _ => return None,
    };
    Some(opcode)
}

fn selected_trace_call_allowed_in_scope(
    opcode: SelectedTraceCallOpcode,
    scope: SelectedTraceExpressionScope,
) -> bool {
    scope == SelectedTraceExpressionScope::Body
        || !matches!(
            opcode,
            SelectedTraceCallOpcode::Message
                | SelectedTraceCallOpcode::SetTraceControlWord
                | SelectedTraceCallOpcode::SetSequentialTraceToken
                | SelectedTraceCallOpcode::GetSequentialTraceToken
                | SelectedTraceCallOpcode::ReturnTrace
                | SelectedTraceCallOpcode::ExceptionTrace
                | SelectedTraceCallOpcode::Display
                | SelectedTraceCallOpcode::Silent
                | SelectedTraceCallOpcode::EnableTrace
                | SelectedTraceCallOpcode::EnableTraceFor
                | SelectedTraceCallOpcode::DisableTrace
                | SelectedTraceCallOpcode::DisableTraceFor
                | SelectedTraceCallOpcode::Trace
                | SelectedTraceCallOpcode::TraceFor
                | SelectedTraceCallOpcode::Caller
                | SelectedTraceCallOpcode::CallerLine
                | SelectedTraceCallOpcode::CurrentStacktrace
                | SelectedTraceCallOpcode::ProcessDump
        )
}

// erl_db_util.c guard_tab marks TCW as DBIF_TRACE only; its special
// trace forms use check_trace. The remaining shared catalog is DBIF_ALL.
fn selected_table_call_allowed(opcode: SelectedTraceCallOpcode) -> bool {
    selected_trace_call_allowed_in_scope(opcode, SelectedTraceExpressionScope::Guard)
        && !matches!(
            opcode,
            SelectedTraceCallOpcode::GetTraceControlWord
                | SelectedTraceCallOpcode::IsSequentialTrace
        )
}

enum CompileState {
    Reading,
    Validating,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedTraceExpressionScope {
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

fn source_edge(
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

struct InputPathNode {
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
    paths: Vec<InputPathNode>,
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
enum EtsMatchTask {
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
    pattern: Arc<SelectedTraceMatchProgram>,
    object: Arc<SelectedTraceMatchProgram>,
    tasks: Vec<EtsMatchTask>,
    bindings: Vec<Option<SourceNodeId>>,
    started: bool,
    terminal: bool,
    matched: bool,
}

fn ets_exact_event_equal(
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

    fn node(
        program: &SelectedTraceMatchProgram,
        id: SourceNodeId,
    ) -> Result<&SourceNode, SelectedEtsPatternMatchRejection> {
        program
            .nodes
            .get(id.0 as usize)
            .ok_or(SelectedEtsPatternMatchRejection::Projection)
    }

    fn edge(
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

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(name: &'static str) -> OwnedTermBoundedVisitEvent {
        OwnedTermBoundedVisitEvent::Atom(Atom::known(name))
    }

    fn small(value: i64) -> Vec<OwnedTermBoundedVisitEvent> {
        vec![OwnedTermBoundedVisitEvent::Small(value)]
    }

    fn tuple(children: Vec<Vec<OwnedTermBoundedVisitEvent>>) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut events = vec![OwnedTermBoundedVisitEvent::BeginTuple {
            arity: children.len(),
        }];
        for child in children {
            events.extend(child);
        }
        events.push(OwnedTermBoundedVisitEvent::End);
        events
    }

    fn map(
        pairs: Vec<(
            Vec<OwnedTermBoundedVisitEvent>,
            Vec<OwnedTermBoundedVisitEvent>,
        )>,
    ) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut events = vec![OwnedTermBoundedVisitEvent::BeginMap {
            pair_count: pairs.len(),
        }];
        for (key, value) in pairs {
            events.extend(key);
            events.extend(value);
        }
        events.push(OwnedTermBoundedVisitEvent::End);
        events
    }

    fn list(values: Vec<Vec<OwnedTermBoundedVisitEvent>>) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut tail = vec![OwnedTermBoundedVisitEvent::Nil];
        for value in values.into_iter().rev() {
            let mut next = vec![OwnedTermBoundedVisitEvent::BeginCons];
            next.extend(value);
            next.extend(tail);
            next.push(OwnedTermBoundedVisitEvent::End);
            tail = next;
        }
        tail
    }

    fn clause(
        pattern: Vec<OwnedTermBoundedVisitEvent>,
        guards: Vec<Vec<OwnedTermBoundedVisitEvent>>,
        body: Vec<Vec<OwnedTermBoundedVisitEvent>>,
    ) -> Vec<OwnedTermBoundedVisitEvent> {
        tuple(vec![pattern, list(guards), list(body)])
    }

    fn call(
        operator: &'static str,
        arguments: Vec<Vec<OwnedTermBoundedVisitEvent>>,
    ) -> Vec<OwnedTermBoundedVisitEvent> {
        let mut fields = vec![vec![atom(operator)]];
        fields.extend(arguments);
        tuple(fields)
    }

    fn build_source_index(events: &[OwnedTermBoundedVisitEvent]) -> SourceIndexBuilder {
        let mut builder = SourceIndexBuilder::new();
        let bound = events.len().saturating_add(1);
        builder
            .reserve(SelectedTraceMatchCompileCapacity {
                nodes: bound,
                edges: bound,
                frames: bound,
                ..Default::default()
            })
            .unwrap();
        for event in events {
            builder.process(event).unwrap();
        }
        assert!(builder.frames.is_empty());
        assert!(builder.root.is_some());
        builder
    }

    fn validate_builder(
        builder: &mut SourceIndexBuilder,
        target: TraceMatchSpecTarget,
    ) -> Result<usize, SelectedTraceMatchCompileRejection> {
        let root = builder.root.unwrap();
        let mut tasks = vec![ValidationTask::ClauseList(root)];
        let mut bindings = Vec::with_capacity(MAX_SELECTED_TRACE_VARIABLES);
        let labels = (0..MAX_SELECTED_TRACE_VARIABLES as u32).collect::<Vec<_>>();
        let mut generation = 0;
        let mut work = 0;
        while let Some(task) = tasks.pop() {
            required_variable_capacity(builder, task)?;
            let expansion = validation_expansion(builder, target, false, None, &[], task)?;
            install_validation_opcode(
                builder,
                &mut bindings,
                &mut generation,
                &labels,
                target,
                false,
                task,
            )?;
            if let Some(second) = expansion[1] {
                tasks.push(second);
            }
            if let Some(first) = expansion[0] {
                tasks.push(first);
            }
            work += 1;
        }
        Ok(work)
    }

    #[test]
    fn replacement_key_proof_distinguishes_local_fun_generation() {
        let fun = |uniq| {
            vec![
                OwnedTermBoundedVisitEvent::BeginFun(OwnedTermFunHeader {
                    kind: dreamvm_term::FunKind::Local,
                    module: Atom::known("erlang"),
                    function: Atom::known("self"),
                    arity: 0,
                    fun_label: 1,
                    index: 1,
                    old_index: 1,
                    old_uniq: 7,
                    new_uniq: Some([uniq; 16]),
                    creator: None,
                    env_len: 0,
                }),
                OwnedTermBoundedVisitEvent::End,
            ]
        };
        for (replacement_uniq, accepted) in [(1, true), (2, false)] {
            let events = list(vec![clause(
                tuple(vec![fun(1)]),
                vec![],
                vec![call("const", vec![tuple(vec![fun(replacement_uniq)])])],
            )]);
            let builder = build_source_index(&events);
            let (clause, _) = builder.two_children(builder.root.unwrap()).unwrap();
            let (pattern, _, body) = builder.three_children(clause).unwrap();
            let mut tasks = vec![ValidationTask::ReplaceBody { pattern, body }];
            let mut result = Ok(());
            let mut steps = 0;
            while let Some(task) = tasks.pop() {
                steps += 1;
                match replace_key_expansion(&builder, &events, 1, task) {
                    Ok(expansion) => {
                        if let Some(second) = expansion[1] {
                            tasks.push(second);
                        }
                        if let Some(first) = expansion[0] {
                            tasks.push(first);
                        }
                    }
                    Err(rejection) => {
                        result = Err(rejection);
                        break;
                    }
                }
            }
            assert_eq!(result.is_ok(), accepted);
            assert!(steps <= events.len());
        }
    }

    fn synthetic_program(
        events: Vec<OwnedTermBoundedVisitEvent>,
        target: TraceMatchSpecTarget,
    ) -> Arc<SelectedTraceMatchProgram> {
        let mut builder = build_source_index(&events);
        validate_builder(&mut builder, target).unwrap();
        Arc::new(SelectedTraceMatchProgram {
            identity: NEXT_SELECTED_TRACE_PROGRAM_ID.fetch_add(1, Ordering::Relaxed),
            source: OwnedTerm::portable_nil(),
            original_source: None,
            target,
            backtrace_depth: 8,
            nodes: builder.nodes,
            edges: builder.edges,
            root: builder.root.unwrap(),
            variable_slots: MAX_SELECTED_TRACE_VARIABLES,
            variable_labels: (0..MAX_SELECTED_TRACE_VARIABLES as u32).collect(),
            ets_pattern: false,
            ets_object: false,
            ets_match_spec: false,
            ets_replace_keypos: None,
            ets_ordered_bounds: false,
            ets_events: None,
            ets_node_owners: Vec::new(),
        })
    }

    fn synthetic_ets_program(
        events: Vec<OwnedTermBoundedVisitEvent>,
        pattern: bool,
    ) -> Arc<SelectedTraceMatchProgram> {
        let mut builder = build_source_index(&events);
        let mut labels = Vec::with_capacity(MAX_SELECTED_TRACE_VARIABLES);
        if pattern {
            let mut tasks = vec![ValidationTask::Pattern {
                node: builder.root.unwrap(),
                ground_map_key: false,
            }];
            while let Some(task) = tasks.pop() {
                let expansion = validation_expansion(
                    &builder,
                    TraceMatchSpecTarget::Call,
                    false,
                    None,
                    &[],
                    task,
                )
                .unwrap();
                if let ValidationTask::Pattern { node, .. } = task {
                    let opcode = ets_pattern_opcode_for(&builder, node).unwrap();
                    builder.nodes[node.0 as usize].pattern_opcode = Some(opcode);
                    if let SelectedTracePatternOpcode::Bind(label) = opcode
                        && let Err(index) = labels.binary_search(&label)
                    {
                        labels.insert(index, label);
                    }
                }
                if let Some(second) = expansion[1] {
                    tasks.push(second);
                }
                if let Some(first) = expansion[0] {
                    tasks.push(first);
                }
            }
        }
        Arc::new(SelectedTraceMatchProgram {
            identity: NEXT_SELECTED_TRACE_PROGRAM_ID.fetch_add(1, Ordering::Relaxed),
            source: OwnedTerm::portable_nil(),
            original_source: None,
            target: TraceMatchSpecTarget::Call,
            backtrace_depth: 8,
            nodes: builder.nodes,
            edges: builder.edges,
            root: builder.root.unwrap(),
            variable_slots: labels.len(),
            variable_labels: labels,
            ets_pattern: pattern,
            ets_object: !pattern,
            ets_match_spec: false,
            ets_replace_keypos: None,
            ets_ordered_bounds: false,
            ets_events: Some(events),
            ets_node_owners: Vec::new(),
        })
    }

    fn synthetic_ets_match(
        pattern: Vec<OwnedTermBoundedVisitEvent>,
        object: Vec<OwnedTermBoundedVisitEvent>,
    ) -> bool {
        let pattern = synthetic_ets_program(pattern, true);
        let object = synthetic_ets_program(object, false);
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, object).unwrap();
        loop {
            match matcher.resume(1).unwrap() {
                SelectedEtsPatternMatchProgress::Pending { .. } => {}
                SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => {
                    matcher.reserve_capacity(required).unwrap();
                }
                SelectedEtsPatternMatchProgress::Ready { matched, .. } => return matched,
            }
        }
    }

    #[test]
    fn completed_ets_bindings_keep_numeric_slots_and_object_owner() {
        use OwnedTermBoundedVisitEvent as Event;
        let pattern = synthetic_ets_program(
            vec![
                Event::BeginTuple { arity: 3 },
                Event::Atom(Atom::known("$1000000")),
                Event::Atom(Atom::known("$2")),
                Event::Atom(Atom::known("$2")),
                Event::End,
            ],
            true,
        );
        let object = synthetic_ets_program(
            vec![
                Event::BeginTuple { arity: 3 },
                Event::Small(10),
                Event::Small(20),
                Event::Small(20),
                Event::End,
            ],
            false,
        );
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, object).unwrap();
        assert!(matcher.binding_node(2).is_none());
        loop {
            match matcher.resume(1).unwrap() {
                SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => {
                    matcher.reserve_capacity(required).unwrap();
                }
                SelectedEtsPatternMatchProgress::Pending { .. } => {}
                SelectedEtsPatternMatchProgress::Ready { matched, .. } => {
                    assert!(matched);
                    break;
                }
            }
        }
        assert_eq!(matcher.binding_slot_count(), 2);
        assert!(matcher.binding_node(2).is_none());
        let program = matcher.object_program();
        assert!(matches!(
            program.program_node_shape(matcher.binding_node(0).unwrap()),
            Some(SelectedTraceProgramNodeShape::Small(20))
        ));
        assert!(matches!(
            program.program_node_shape(matcher.binding_node(1).unwrap()),
            Some(SelectedTraceProgramNodeShape::Small(10))
        ));
    }

    fn resume_object_compile(
        compiler: &mut SelectedTraceMatchCompileWorkspace,
    ) -> Arc<SelectedTraceMatchProgram> {
        loop {
            match compiler.resume(1).unwrap() {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => return program,
            }
        }
    }

    fn resume_object_match(matcher: &mut SelectedEtsPatternMatchWorkspace) -> bool {
        loop {
            match matcher.resume(1).unwrap() {
                SelectedEtsPatternMatchProgress::Pending { .. } => {}
                SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => {
                    matcher.reserve_capacity(required).unwrap();
                }
                SelectedEtsPatternMatchProgress::Ready { matched, .. } => return matched,
            }
        }
    }

    #[test]
    fn completed_ets_object_match_recycles_only_unshared_index_storage() {
        let mut compiler = SelectedTraceMatchCompileWorkspace::new_ets_object(
            OwnedTerm::portable_atom(Atom::known("first")),
        );
        let first_program = resume_object_compile(&mut compiler);
        let node_capacity = first_program.nodes.capacity();
        let edge_capacity = first_program.edges.capacity();
        let event_capacity = first_program
            .ets_events
            .as_ref()
            .expect("ETS object events")
            .capacity();
        let owner_capacity = first_program.ets_node_owners.capacity();
        let pattern = synthetic_ets_program(vec![atom("_")], true);
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, first_program).unwrap();
        assert!(resume_object_match(&mut matcher));

        assert!(compiler.recycle_completed_ets_object(matcher));
        assert!(compiler.builder.nodes.capacity() >= node_capacity);
        assert!(compiler.builder.edges.capacity() >= edge_capacity);
        assert!(compiler.ets_events.capacity() >= event_capacity);
        assert!(compiler.ets_node_owners.capacity() >= owner_capacity);

        compiler
            .prepare_next_ets_object(OwnedTerm::portable_atom(Atom::known("second")))
            .unwrap();
        let second_program = resume_object_compile(&mut compiler);
        assert_eq!(second_program.node_count(), 1);
        assert!(matches!(
            second_program.program_node_shape(SelectedTraceProgramNode {
                program: second_program.identity,
                ordinal: second_program.root.0,
            }),
            Some(SelectedTraceProgramNodeShape::Atom(atom)) if atom.as_str() == "second"
        ));

        let mut shared_compiler = SelectedTraceMatchCompileWorkspace::new_ets_object(
            OwnedTerm::portable_atom(Atom::known("shared")),
        );
        let shared_program = resume_object_compile(&mut shared_compiler);
        let observer = Arc::clone(&shared_program);
        let pattern = synthetic_ets_program(vec![atom("_")], true);
        let mut matcher = SelectedEtsPatternMatchWorkspace::new(pattern, shared_program).unwrap();
        assert!(resume_object_match(&mut matcher));
        assert!(!shared_compiler.recycle_completed_ets_object(matcher));
        assert_eq!(observer.node_count(), 1);
        assert!(matches!(
            observer.program_node_shape(SelectedTraceProgramNode {
                program: observer.identity,
                ordinal: observer.root.0,
            }),
            Some(SelectedTraceProgramNodeShape::Atom(atom)) if atom.as_str() == "shared"
        ));
        shared_compiler
            .prepare_next_ets_object(OwnedTerm::portable_nil())
            .unwrap();
        assert!(resume_object_compile(&mut shared_compiler).ets_object);
    }

    fn compile_real(
        source: OwnedTerm,
    ) -> Result<Arc<SelectedTraceMatchProgram>, SelectedTraceMatchCompileFailure> {
        let mut workspace =
            SelectedTraceMatchCompileWorkspace::new(source, TraceMatchSpecTarget::Call);
        loop {
            match workspace.resume(1)? {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = workspace
                        .take_source_build()
                        .expect("retained normalization plan");

                    workspace
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    workspace.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => return Ok(program),
            }
        }
    }

    #[test]
    fn standalone_ets_pattern_compiles_and_matches_without_a_trace_clause() {
        let mut compiler = SelectedTraceMatchCompileWorkspace::new_ets_pattern(
            OwnedTerm::portable_atom(Atom::known("_")),
        );
        let program = loop {
            match compiler.resume(1).unwrap() {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => break program,
            }
        };
        assert!(program.is_ets_pattern());
        let mut evaluation = SelectedTraceMatchEvaluationWorkspace::new(program);
        loop {
            match evaluation.resume(1).unwrap() {
                SelectedTraceMatchEvaluationProgress::Pending { .. } => {}
                SelectedTraceMatchEvaluationProgress::NeedCapacity { required, .. } => {
                    evaluation.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchEvaluationProgress::NeedSemantic { .. } => {
                    panic!("wildcard pattern needs no semantic reply")
                }
                SelectedTraceMatchEvaluationProgress::Ready { outcome, .. } => {
                    assert!(outcome.emit);
                    break;
                }
            }
        }
    }

    #[test]
    fn ets_object_pattern_reuses_tuple_binding_and_nested_map_subset() {
        let repeated = || {
            tuple(vec![
                vec![atom("repeat")],
                vec![atom("$1")],
                vec![atom("$1")],
            ])
        };
        assert!(synthetic_ets_match(
            repeated(),
            tuple(vec![
                vec![atom("repeat")],
                vec![atom("red")],
                vec![atom("red")]
            ])
        ));
        assert!(!synthetic_ets_match(
            repeated(),
            tuple(vec![
                vec![atom("repeat")],
                vec![atom("red")],
                vec![atom("blue")]
            ])
        ));

        let compound_key = || tuple(vec![vec![atom("key")], vec![atom("$256")]]);
        let pattern = || {
            tuple(vec![
                vec![atom("nested")],
                map(vec![(compound_key(), vec![atom("$1")])]),
                vec![atom("$1")],
            ])
        };
        let matching = tuple(vec![
            vec![atom("nested")],
            map(vec![
                (compound_key(), vec![atom("red")]),
                (vec![atom("extra")], small(2)),
            ]),
            vec![atom("red")],
        ]);
        let mismatching = tuple(vec![
            vec![atom("nested")],
            map(vec![(compound_key(), vec![atom("blue")])]),
            vec![atom("red")],
        ]);
        assert!(synthetic_ets_match(pattern(), matching));
        assert!(!synthetic_ets_match(pattern(), mismatching));
    }

    fn true_outcome() -> SelectedTraceBodyOutcome {
        SelectedTraceBodyOutcome {
            emit: true,
            result_slot: Some(0),
            return_trace: false,
            exception_trace: false,
            silent: None,
            flag_actions: Vec::new().into_boxed_slice(),
        }
    }

    fn next_semantic(
        workspace: &mut SelectedTraceMatchEvaluationWorkspace,
        total_work: &mut usize,
    ) -> SelectedTraceSemanticRequest {
        loop {
            match workspace.resume(1).unwrap() {
                SelectedTraceMatchEvaluationProgress::Pending { work_charged } => {
                    *total_work += work_charged;
                }
                SelectedTraceMatchEvaluationProgress::NeedCapacity {
                    work_charged,
                    required,
                } => {
                    *total_work += work_charged;
                    workspace.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchEvaluationProgress::NeedSemantic {
                    work_charged,
                    request,
                } => {
                    *total_work += work_charged;
                    return request;
                }
                SelectedTraceMatchEvaluationProgress::Ready { .. } => {
                    panic!("expected one semantic request")
                }
            }
        }
    }

    #[test]
    fn empty_spec_compiles_with_exact_no_growth_resume() {
        let program = compile_real(OwnedTerm::portable_nil()).unwrap();
        assert_eq!(program.node_count(), 1);
        assert_eq!(program.target(), TraceMatchSpecTarget::Call);
    }

    #[test]
    fn malformed_source_is_recovered_before_publication() {
        let source = OwnedTerm::portable_atom(Atom::known("not_a_match_spec"));
        let mut workspace =
            SelectedTraceMatchCompileWorkspace::new(source, TraceMatchSpecTarget::Call);
        let failure = loop {
            match workspace.resume(1) {
                Ok(SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }) => {
                    let plan = workspace
                        .take_source_build()
                        .expect("retained normalization plan");

                    workspace
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                Ok(SelectedTraceMatchCompileProgress::NeedCapacity { required, .. }) => {
                    workspace.reserve_capacity(required).unwrap();
                }
                Ok(SelectedTraceMatchCompileProgress::Ready { .. }) => {
                    panic!("malformed source published")
                }
                Err(failure) => break failure,
            }
        };
        assert!(matches!(
            failure.rejection,
            SelectedTraceMatchCompileRejection::Invalid(_)
        ));
        let recovered = workspace.recover_failed_source().unwrap();
        assert_eq!(
            recovered.as_portable_atom().map(Atom::as_str),
            Some("not_a_match_spec")
        );
    }

    #[test]
    fn bound_variables_are_admitted_and_unbound_uses_are_rejected() {
        let accepted = list(vec![clause(
            vec![atom("$0")],
            Vec::new(),
            vec![vec![atom("$0")]],
        )]);
        let mut accepted = build_source_index(&accepted);
        validate_builder(&mut accepted, TraceMatchSpecTarget::Call).unwrap();

        let rejected = list(vec![clause(
            vec![atom("$1")],
            Vec::new(),
            vec![vec![atom("$2")]],
        )]);
        let mut rejected = build_source_index(&rejected);
        assert!(matches!(
            validate_builder(&mut rejected, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::Invalid(
                "match-spec expression uses an unbound variable"
            ))
        ));

        let over_bound = list(vec![clause(
            tuple(
                (0..=MAX_SELECTED_TRACE_VARIABLES)
                    .map(|label| {
                        vec![OwnedTermBoundedVisitEvent::Atom(
                            Atom::from_utf8(format!("${label}").as_bytes()).unwrap(),
                        )]
                    })
                    .collect(),
            ),
            Vec::new(),
            vec![vec![atom("true")]],
        )]);
        let mut over_bound = build_source_index(&over_bound);
        assert!(matches!(
            validate_builder(&mut over_bound, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::SystemLimit)
        ));
    }

    fn owned_sparse_table_spec(second_clause_unbound: bool) -> OwnedTerm {
        use dreamvm_term::PreparedTermBuildPlan;
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let label = builder.atom(Atom::known("$2147483647"))?;
            let guard_name = builder.atom(Atom::known("is_integer"))?;
            let guard = builder.tuple(&[guard_name, label])?;
            let nil = builder.nil()?;
            let guards = builder.cons(guard, nil)?;
            let body = builder.cons(label, nil)?;
            let first = builder.tuple(&[label, guards, body])?;
            let tail = if second_clause_unbound {
                let wildcard = builder.atom(Atom::known("_"))?;
                let second_body = builder.cons(label, nil)?;
                let second = builder.tuple(&[wildcard, nil, second_body])?;
                builder.cons(second, nil)?
            } else {
                nil
            };
            let source = builder.cons(first, tail)?;
            builder.select_result(source)
        })
        .unwrap();
        materialize_compiler_source(plan)
    }

    fn materialize_compiler_source(plan: dreamvm_term::PreparedTermBuildPlan) -> OwnedTerm {
        use dreamvm_term::{
            RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap, VmIdentityDomain,
            VmIdentityRuntimeOwner,
        };

        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
        let atoms = dreamvm_atom_table::AtomTable::new(128);
        let plan = plan
            .prepare_same_vm_process_term_build(
                |atom: Atom| atoms.intern(atom.as_str()),
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
        let installed = heap
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        heap.detach_term(&lease, installed.exported_root)
            .unwrap()
            .into_owned()
            .unwrap()
    }

    #[test]
    fn normalized_map_key_collision_is_a_retained_typed_refusal() {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let head = builder.atom(Atom::known("$25"))?;
            let first_key = builder.atom(Atom::known("$0"))?;
            let alias_key = builder.atom(Atom::known("$4294967296"))?;
            let first = builder.atom(Atom::known("zero"))?;
            let alias = builder.atom(Atom::known("wrapped"))?;
            let map = builder.canonical_map(
                &[(first_key, first), (alias_key, alias)],
                dreamvm_term::CanonicalMapBuildBudget::new(2, 16, usize::MAX, usize::MAX),
            )?;
            let constant = builder.atom(Atom::known("const"))?;
            let expression = builder.tuple(&[constant, map])?;
            let nil = builder.nil()?;
            let body = builder.cons(expression, nil)?;
            let clause = builder.tuple(&[head, nil, body])?;
            let source = builder.cons(clause, nil)?;
            builder.select_result(source)
        })
        .unwrap();
        let mut compiler = SelectedTraceMatchCompileWorkspace::new_ets_match_spec(
            materialize_compiler_source(plan),
        );
        let failure = loop {
            match compiler.resume(1) {
                Ok(SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(SelectedTraceMatchCompileProgress::NeedCapacity { required, .. }) => {
                    compiler.reserve_capacity(required).unwrap();
                }
                Ok(
                    SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }
                    | SelectedTraceMatchCompileProgress::Ready { .. },
                ) => {
                    panic!("colliding source must not publish a shortened canonical map")
                }
                Err(failure) => break failure,
            }
        };
        assert_eq!(
            failure.rejection,
            SelectedTraceMatchCompileRejection::Invalid(
                "match-variable rewriting collapses map keys",
            )
        );
        assert_eq!(failure.work_charged, 1);
        assert!(compiler.recover_failed_source().is_some());
    }

    #[test]
    fn sparse_table_label_survives_full_compile_and_evaluate() {
        const LABEL: u32 = 0;
        let mut compiler =
            SelectedTraceMatchCompileWorkspace::new_ets_match_spec(owned_sparse_table_spec(false));
        let program = loop {
            match compiler.resume(1).unwrap() {
                SelectedTraceMatchCompileProgress::Pending { .. } => {}
                SelectedTraceMatchCompileProgress::NeedSourceBuild { .. } => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                    compiler.reserve_capacity(required).unwrap();
                }
                SelectedTraceMatchCompileProgress::Ready { program, .. } => break program,
            }
        };
        assert_eq!(program.variable_slots, 1);
        assert_eq!(program.variable_labels, [LABEL]);

        let mut evaluation = SelectedTraceMatchEvaluationWorkspace::new_ets_select(program);
        let mut work = 0;
        let guard = next_semantic(&mut evaluation, &mut work);
        assert_eq!(evaluation.variable_slot_count(), 1);
        assert!(evaluation.variable_input_path(LABEL).is_some());
        assert!(evaluation.variable_input_path(2_147_483_647).is_none());
        assert_eq!(
            evaluation.variable_input_path_at_slot(0),
            evaluation.variable_input_path(LABEL)
        );
        assert!(evaluation.variable_input_path_at_slot(1).is_none());
        let guard_recipe = match guard.operation() {
            SelectedTraceSemanticOperation::EvaluateGuard { recipe } => recipe,
            _ => panic!("expected guard over the sparse variable"),
        };
        let guard_view = evaluation.value_recipe(guard_recipe).unwrap();
        assert_eq!(
            guard_view.opcode,
            SelectedTraceValueRecipeOpcode::Call(SelectedTraceCallOpcode::IsInteger)
        );
        let guard_input = evaluation.value_recipe(guard_view.operands[0]).unwrap();
        let SelectedTraceValueRecipeOpcode::Input(path) = guard_input.opcode else {
            panic!("guard did not read the sparse head binding")
        };
        assert_eq!(
            evaluation.input_path_root(path),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        evaluation.accept_reply(guard.reply_boolean(true)).unwrap();

        let body = next_semantic(&mut evaluation, &mut work);
        let body_recipe = match body.operation() {
            SelectedTraceSemanticOperation::EvaluateBody { recipe } => recipe,
            _ => panic!("expected table result over the sparse variable"),
        };
        let body_view = evaluation.value_recipe(body_recipe).unwrap();
        assert_eq!(body_view.opcode, SelectedTraceValueRecipeOpcode::Sequence);
        let body_input = evaluation.value_recipe(body_view.operands[0]).unwrap();
        let SelectedTraceValueRecipeOpcode::Input(path) = body_input.opcode else {
            panic!("body did not read the sparse head binding")
        };
        assert_eq!(
            evaluation.input_path_root(path),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        evaluation
            .accept_reply(body.reply_body(true_outcome()))
            .unwrap();
        assert!(matches!(
            evaluation.resume(1).unwrap(),
            SelectedTraceMatchEvaluationProgress::Ready { .. }
        ));
    }

    #[test]
    fn sparse_table_binding_does_not_leak_to_the_next_clause() {
        let mut compiler =
            SelectedTraceMatchCompileWorkspace::new_ets_match_spec(owned_sparse_table_spec(true));
        let rejection = loop {
            match compiler.resume(1) {
                Ok(SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }) => {
                    let plan = compiler
                        .take_source_build()
                        .expect("retained normalization plan");

                    compiler
                        .finish_source_build(materialize_compiler_source(plan))
                        .unwrap();
                }

                Ok(SelectedTraceMatchCompileProgress::NeedCapacity { required, .. }) => {
                    compiler.reserve_capacity(required).unwrap();
                }
                Ok(SelectedTraceMatchCompileProgress::Ready { .. }) => {
                    panic!("unbound second-clause variable compiled")
                }
                Err(failure) => break failure.rejection,
            }
        };
        assert_eq!(
            rejection,
            SelectedTraceMatchCompileRejection::Invalid(
                "match-spec expression uses an unbound variable"
            )
        );
    }

    #[test]
    fn expression_nesting_limit_excludes_literal_graphs_and_siblings() {
        let nested_or = |depth| {
            let mut events = Vec::new();
            for _ in 0..depth {
                events.push(OwnedTermBoundedVisitEvent::BeginTuple { arity: 3 });
                events.push(atom("or"));
            }
            events.push(atom("true"));
            for _ in 0..depth {
                events.push(atom("true"));
                events.push(OwnedTermBoundedVisitEvent::End);
            }
            events
        };
        let specification = |guards| list(vec![clause(vec![atom("_")], guards, Vec::new())]);
        let accepted = specification(vec![nested_or(MAX_SELECTED_EXPRESSION_DESCENTS)]);
        validate_builder(
            &mut build_source_index(&accepted),
            TraceMatchSpecTarget::Call,
        )
        .unwrap();

        let rejected = specification(vec![nested_or(5000)]);
        assert!(matches!(
            validate_builder(
                &mut build_source_index(&rejected),
                TraceMatchSpecTarget::Call
            ),
            Err(SelectedTraceMatchCompileRejection::SystemLimit)
        ));
        let literal = specification(vec![call(
            "is_tuple",
            vec![call("const", vec![nested_or(5000)])],
        )]);
        validate_builder(
            &mut build_source_index(&literal),
            TraceMatchSpecTarget::Call,
        )
        .unwrap();

        let siblings = specification((0..5000).map(|_| vec![atom("true")]).collect());
        validate_builder(
            &mut build_source_index(&siblings),
            TraceMatchSpecTarget::Call,
        )
        .unwrap();
    }

    #[test]
    fn trace_actions_are_body_only_and_empty_bodies_remain_legal() {
        let message = call("message", vec![vec![atom("true")]]);
        let guarded = list(vec![clause(
            vec![atom("_")],
            vec![message],
            vec![vec![atom("true")]],
        )]);
        let mut guarded = build_source_index(&guarded);
        assert!(matches!(
            validate_builder(&mut guarded, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::Invalid(
                "trace action found in match-spec guard"
            ))
        ));

        let actions = [
            call("message", vec![vec![atom("true")]]),
            call("set_seq_token", vec![vec![atom("label")], small(17)]),
            call("get_seq_token", Vec::new()),
            call("return_trace", Vec::new()),
            call("exception_trace", Vec::new()),
            call("display", vec![vec![atom("$0")]]),
            call("silent", vec![vec![atom("true")]]),
            call("enable_trace", vec![vec![atom("call")]]),
            call("enable_trace", vec![vec![atom("$0")], vec![atom("call")]]),
            call("disable_trace", vec![vec![atom("call")]]),
            call("disable_trace", vec![vec![atom("$0")], vec![atom("call")]]),
            call(
                "trace",
                vec![list(Vec::new()), list(vec![vec![atom("call")]])],
            ),
            call(
                "trace",
                vec![
                    vec![atom("$0")],
                    list(Vec::new()),
                    list(vec![vec![atom("call")]]),
                ],
            ),
            call("caller", Vec::new()),
            call("caller_line", Vec::new()),
            call("current_stacktrace", Vec::new()),
            call("current_stacktrace", vec![small(5)]),
            call("process_dump", Vec::new()),
        ];
        let body = list(vec![clause(
            vec![atom("$0")],
            Vec::new(),
            actions.into_iter().collect(),
        )]);
        let mut body = build_source_index(&body);
        validate_builder(&mut body, TraceMatchSpecTarget::Call).unwrap();

        let empty = list(vec![clause(vec![atom("_")], Vec::new(), Vec::new())]);
        let mut empty = build_source_index(&empty);
        validate_builder(&mut empty, TraceMatchSpecTarget::Receive).unwrap();
    }

    #[test]
    fn dynamic_element_and_trace_special_form_constraints_match_otp() {
        let accepted = list(vec![clause(
            vec![atom("$0")],
            vec![
                call("is_seq_trace", Vec::new()),
                call("get_tcw", Vec::new()),
            ],
            vec![
                call("set_tcw", vec![small(0)]),
                call("element", vec![vec![atom("$0")], vec![atom("$_")]]),
            ],
        )]);
        let mut accepted = build_source_index(&accepted);
        validate_builder(&mut accepted, TraceMatchSpecTarget::Call).unwrap();

        // OTP guard_tab marks set_tcw/1 DBIF_TRACE_BODY only.
        let rejected_guard = list(vec![clause(
            vec![atom("_")],
            vec![call("set_tcw", vec![small(0)])],
            vec![vec![atom("true")]],
        )]);
        let mut rejected_guard = build_source_index(&rejected_guard);
        assert!(matches!(
            validate_builder(&mut rejected_guard, TraceMatchSpecTarget::Call),
            Err(SelectedTraceMatchCompileRejection::Invalid(
                "trace action found in match-spec guard"
            ))
        ));

        for depth in [small(-1), vec![atom("$0")]] {
            let rejected = list(vec![clause(
                vec![atom("$0")],
                Vec::new(),
                vec![call("current_stacktrace", vec![depth])],
            )]);
            let mut rejected = build_source_index(&rejected);
            assert!(matches!(
                validate_builder(&mut rejected, TraceMatchSpecTarget::Call),
                Err(SelectedTraceMatchCompileRejection::Invalid(
                    "current_stacktrace depth must be a nonnegative small integer"
                ))
            ));
        }
    }

    #[test]
    fn every_trace_call_opcode_and_target_gate_is_pinned() {
        use SelectedTraceCallOpcode as Op;
        let rows = [
            ("const", 1, Op::Constant),
            ("element", 2, Op::Element),
            ("+", 2, Op::Add),
            ("-", 2, Op::Subtract),
            ("*", 2, Op::Multiply),
            ("/", 2, Op::FloatDivide),
            ("div", 2, Op::IntegerDivide),
            ("rem", 2, Op::Remainder),
            ("+", 1, Op::UnaryPlus),
            ("-", 1, Op::UnaryMinus),
            ("band", 2, Op::BitAnd),
            ("bor", 2, Op::BitOr),
            ("bxor", 2, Op::BitXor),
            ("bnot", 1, Op::BitNot),
            ("bsl", 2, Op::BitShiftLeft),
            ("bsr", 2, Op::BitShiftRight),
            ("abs", 1, Op::Absolute),
            ("float", 1, Op::Float),
            ("round", 1, Op::Round),
            ("trunc", 1, Op::Truncate),
            ("ceil", 1, Op::Ceiling),
            ("floor", 1, Op::Floor),
            ("hd", 1, Op::Head),
            ("tl", 1, Op::Tail),
            ("length", 1, Op::Length),
            ("size", 1, Op::Size),
            ("tuple_size", 1, Op::TupleSize),
            ("byte_size", 1, Op::ByteSize),
            ("bit_size", 1, Op::BitSize),
            ("map_size", 1, Op::MapSize),
            ("map_get", 2, Op::MapGet),
            ("node", 0, Op::NodeSelf),
            ("node", 1, Op::Node),
            ("self", 0, Op::SelfPid),
            ("min", 2, Op::Minimum),
            ("max", 2, Op::Maximum),
            ("binary_part", 2, Op::BinaryPart2),
            ("binary_part", 3, Op::BinaryPart3),
            ("andalso", 1, Op::AndAlso),
            ("orelse", 1, Op::OrElse),
            ("==", 2, Op::Equal),
            ("/=", 2, Op::NotEqual),
            ("=:=", 2, Op::ExactEqual),
            ("=/=", 2, Op::ExactNotEqual),
            ("<", 2, Op::Less),
            (">", 2, Op::Greater),
            ("=<", 2, Op::LessEqual),
            (">=", 2, Op::GreaterEqual),
            ("is_integer", 1, Op::IsInteger),
            ("is_integer", 3, Op::IsIntegerRange),
            ("is_atom", 1, Op::IsAtom),
            ("is_bitstring", 1, Op::IsBitstring),
            ("is_float", 1, Op::IsFloat),
            ("is_list", 1, Op::IsList),
            ("is_tuple", 1, Op::IsTuple),
            ("is_binary", 1, Op::IsBinary),
            ("is_pid", 1, Op::IsPid),
            ("is_number", 1, Op::IsNumber),
            ("is_reference", 1, Op::IsReference),
            ("is_port", 1, Op::IsPort),
            ("is_function", 1, Op::IsFunction),
            ("is_function", 2, Op::IsFunctionArity),
            ("is_record", 3, Op::IsRecord),
            ("is_map", 1, Op::IsMap),
            ("is_map_key", 2, Op::IsMapKey),
            ("is_boolean", 1, Op::IsBoolean),
            ("not", 1, Op::Not),
            ("and", 1, Op::And),
            ("or", 1, Op::Or),
            ("xor", 2, Op::Xor),
            ("get_tcw", 0, Op::GetTraceControlWord),
            ("set_tcw", 1, Op::SetTraceControlWord),
            ("message", 1, Op::Message),
            ("is_seq_trace", 0, Op::IsSequentialTrace),
            ("set_seq_token", 2, Op::SetSequentialTraceToken),
            ("get_seq_token", 0, Op::GetSequentialTraceToken),
            ("return_trace", 0, Op::ReturnTrace),
            ("exception_trace", 0, Op::ExceptionTrace),
            ("display", 1, Op::Display),
            ("silent", 1, Op::Silent),
            ("enable_trace", 1, Op::EnableTrace),
            ("enable_trace", 2, Op::EnableTraceFor),
            ("disable_trace", 1, Op::DisableTrace),
            ("disable_trace", 2, Op::DisableTraceFor),
            ("trace", 2, Op::Trace),
            ("trace", 3, Op::TraceFor),
            ("caller", 0, Op::Caller),
            ("caller_line", 0, Op::CallerLine),
            ("current_stacktrace", 0, Op::CurrentStacktrace),
            ("current_stacktrace", 1, Op::CurrentStacktrace),
            ("process_dump", 0, Op::ProcessDump),
        ];
        for (name, arity, expected) in rows {
            assert_eq!(
                selected_trace_call_opcode(name, arity, TraceMatchSpecTarget::Call),
                Some(expected),
                "{name}/{arity}"
            );
        }
        for (name, arity) in [
            ("silent", 1),
            ("enable_trace", 1),
            ("enable_trace", 2),
            ("disable_trace", 1),
            ("disable_trace", 2),
            ("trace", 2),
            ("trace", 3),
            ("caller", 0),
            ("caller_line", 0),
            ("current_stacktrace", 0),
            ("current_stacktrace", 1),
            ("process_dump", 0),
            ("is_seq_trace", 0),
            ("set_seq_token", 2),
            ("get_seq_token", 0),
        ] {
            assert_eq!(
                selected_trace_call_opcode(name, arity, TraceMatchSpecTarget::Receive),
                None,
                "receive accepted {name}/{arity}"
            );
        }
        assert_eq!(
            selected_trace_call_opcode("caller", 0, TraceMatchSpecTarget::Send),
            None
        );
        assert_eq!(
            selected_trace_call_opcode("caller_line", 0, TraceMatchSpecTarget::Send),
            None
        );
        assert_eq!(
            selected_trace_call_opcode("current_stacktrace", 0, TraceMatchSpecTarget::Send),
            None
        );
        assert_eq!(
            selected_trace_call_opcode("process_dump", 0, TraceMatchSpecTarget::Send),
            Some(Op::ProcessDump)
        );
        assert_eq!(
            selected_trace_call_opcode("is_seq_trace", 0, TraceMatchSpecTarget::Send),
            Some(Op::IsSequentialTrace)
        );
    }

    #[test]
    fn evaluator_qualifies_replies_paths_recipes_and_program_nodes() {
        let pattern = tuple(vec![vec![atom("$1")], vec![atom("$1")]]);
        let events = list(vec![clause(pattern, Vec::new(), vec![vec![atom("true")]])]);
        let program = synthetic_program(events, TraceMatchSpecTarget::Call);
        let mut first = SelectedTraceMatchEvaluationWorkspace::new(program.clone());
        let mut second = SelectedTraceMatchEvaluationWorkspace::new(program.clone());
        let mut work = 0;

        let first_describe = next_semantic(&mut first, &mut work);
        let duplicate_describe = next_semantic(&mut first, &mut work);
        let stale_describe = next_semantic(&mut first, &mut work);
        let second_describe = next_semantic(&mut second, &mut work);
        let foreign_path = match second_describe.operation() {
            SelectedTraceSemanticOperation::Describe { input } => input,
            _ => unreachable!(),
        };
        assert!(matches!(
            first.accept_reply(
                second_describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 })
            ),
            Err(SelectedTraceMatchEvaluationRejection::ForeignReply)
        ));
        assert!(matches!(
            first.accept_reply(first_describe.reply_boolean(true)),
            Err(SelectedTraceMatchEvaluationRejection::ReplyKindMismatch)
        ));
        first
            .accept_reply(
                duplicate_describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 }),
            )
            .unwrap();
        assert!(matches!(
            first.accept_reply(
                stale_describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 })
            ),
            Err(SelectedTraceMatchEvaluationRejection::DuplicateReply)
        ));

        let repeated = next_semantic(&mut first, &mut work);
        let repeated_again = next_semantic(&mut first, &mut work);
        let (left, right) = match repeated.operation() {
            SelectedTraceSemanticOperation::ExactInputs { left, right } => (left, right),
            _ => panic!("expected repeated-variable equality"),
        };
        assert_eq!(
            first.input_path_root(left),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        assert_eq!(
            first.input_path_root(right),
            Some(SelectedTraceInputRole::MatchedObject)
        );
        assert_eq!(first.input_path_root(foreign_path), None);
        first.accept_reply(repeated.reply_boolean(true)).unwrap();
        let body = next_semantic(&mut first, &mut work);
        assert!(matches!(
            first.accept_reply(repeated_again.reply_boolean(true)),
            Err(SelectedTraceMatchEvaluationRejection::StaleReply)
        ));
        let recipe = match body.operation() {
            SelectedTraceSemanticOperation::EvaluateBody { recipe } => recipe,
            _ => panic!("expected body recipe"),
        };
        assert!(first.value_recipe(recipe).is_some());
        assert!(second.value_recipe(recipe).is_none());
        first.accept_reply(body.reply_body(true_outcome())).unwrap();
        match first.resume(1).unwrap() {
            SelectedTraceMatchEvaluationProgress::Ready { outcome, .. } => {
                assert_eq!(outcome, true_outcome())
            }
            _ => panic!("body reply did not finish evaluation"),
        }

        let foreign_program = synthetic_program(
            list(vec![clause(
                tuple(vec![vec![atom("foreign")]]),
                Vec::new(),
                vec![vec![atom("true")]],
            )]),
            TraceMatchSpecTarget::Call,
        );
        let mut foreign_eval = SelectedTraceMatchEvaluationWorkspace::new(foreign_program);
        // Trace heads match the argument tuple. Qualify its shape through the
        // original semantic request before obtaining the foreign literal node.
        let describe = next_semantic(&mut foreign_eval, &mut work);
        assert!(matches!(
            describe.operation(),
            SelectedTraceSemanticOperation::Describe { .. }
        ));
        foreign_eval
            .accept_reply(describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 1 }))
            .unwrap();
        let literal = match next_semantic(&mut foreign_eval, &mut work).operation() {
            SelectedTraceSemanticOperation::ExactInputLiteral { literal, .. } => literal,
            _ => panic!("expected literal comparison"),
        };
        assert!(matches!(
            program.literal_cursor(literal),
            Err(SelectedTraceProgramLiteralRejection::InvalidProgramNode)
        ));
    }

    #[test]
    fn deep_patterns_and_path_reuse_have_a_linear_work_ceiling() {
        const DEPTH: usize = 96;
        let mut pattern = vec![atom("_")];
        for _ in 0..DEPTH {
            pattern = tuple(vec![pattern]);
        }
        let program = synthetic_program(
            list(vec![clause(pattern, Vec::new(), vec![vec![atom("true")]])]),
            TraceMatchSpecTarget::Call,
        );
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        let mut total_work = 0;
        for _ in 0..DEPTH {
            let request = next_semantic(&mut workspace, &mut total_work);
            assert!(matches!(
                request.operation(),
                SelectedTraceSemanticOperation::Describe { .. }
            ));
            workspace
                .accept_reply(request.reply_shape(SelectedTraceValueShape::Tuple { arity: 1 }))
                .unwrap();
        }
        let body = next_semantic(&mut workspace, &mut total_work);
        workspace
            .accept_reply(body.reply_body(true_outcome()))
            .unwrap();
        match workspace.resume(1).unwrap() {
            SelectedTraceMatchEvaluationProgress::Ready { work_charged, .. } => {
                total_work += work_charged
            }
            _ => panic!("deep match did not complete"),
        }
        assert_eq!(workspace.paths.len(), DEPTH + 1);
        assert!(total_work <= DEPTH * 9 + 32, "work={total_work}");
    }

    #[test]
    fn clause_retry_reuses_the_same_qualified_input_path() {
        let first = clause(
            tuple(vec![vec![atom("first")], vec![atom("_")]]),
            Vec::new(),
            vec![vec![atom("true")]],
        );
        let second = clause(
            tuple(vec![vec![atom("second")], vec![atom("_")]]),
            Vec::new(),
            vec![vec![atom("true")]],
        );
        let program = synthetic_program(list(vec![first, second]), TraceMatchSpecTarget::Call);
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        let mut work = 0;

        for clause_index in 0..2 {
            let describe = next_semantic(&mut workspace, &mut work);
            workspace
                .accept_reply(describe.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 }))
                .unwrap();
            let literal = next_semantic(&mut workspace, &mut work);
            workspace
                .accept_reply(literal.reply_boolean(clause_index == 1))
                .unwrap();
        }
        let body = next_semantic(&mut workspace, &mut work);
        workspace
            .accept_reply(body.reply_body(true_outcome()))
            .unwrap();
        assert!(matches!(
            workspace.resume(1).unwrap(),
            SelectedTraceMatchEvaluationProgress::Ready { .. }
        ));
        assert_eq!(workspace.paths.len(), 3);
        assert!(work <= 48, "work={work}");
    }

    #[test]
    fn preadmitted_evaluation_capacity_never_requests_growth() {
        let program = synthetic_program(
            list(vec![clause(
                tuple(vec![vec![atom("$1")], vec![atom("$1")]]),
                Vec::new(),
                vec![vec![atom("true")]],
            )]),
            TraceMatchSpecTarget::Call,
        );
        let mut workspace = SelectedTraceMatchEvaluationWorkspace::new(program);
        workspace
            .reserve_capacity(SelectedTraceMatchEvaluationCapacity {
                tasks: 64,
                paths: 64,
                bindings: MAX_SELECTED_TRACE_VARIABLES,
                recipes: 64,
                recipe_operands: 64,
                values: 64,
            })
            .unwrap();
        loop {
            match workspace.resume(1).unwrap() {
                SelectedTraceMatchEvaluationProgress::Pending { .. } => {}
                SelectedTraceMatchEvaluationProgress::NeedCapacity { .. } => {
                    panic!("preadmitted workspace requested growth")
                }
                SelectedTraceMatchEvaluationProgress::NeedSemantic { request, .. } => {
                    let reply = match request.operation() {
                        SelectedTraceSemanticOperation::Describe { .. } => {
                            request.reply_shape(SelectedTraceValueShape::Tuple { arity: 2 })
                        }
                        SelectedTraceSemanticOperation::ExactInputs { .. } => {
                            request.reply_boolean(true)
                        }
                        SelectedTraceSemanticOperation::EvaluateBody { .. } => {
                            request.reply_body(true_outcome())
                        }
                        operation => panic!("unexpected operation: {operation:?}"),
                    };
                    workspace.accept_reply(reply).unwrap();
                }
                SelectedTraceMatchEvaluationProgress::Ready { outcome, .. } => {
                    assert!(outcome.emit);
                    break;
                }
            }
        }
    }

    struct NilVisitor(bool);

    impl OwnedTermBoundedVisitor for NilVisitor {
        type Error = ();

        fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
            if matches!(event, OwnedTermBoundedVisitEvent::Nil) {
                self.0 = true;
                Ok(())
            } else {
                Err(())
            }
        }
    }

    #[test]
    fn qualified_literal_cursor_charges_and_closes_the_selected_subtree() {
        let program = compile_real(OwnedTerm::portable_nil()).unwrap();
        let node = SelectedTraceProgramNode {
            program: program.identity,
            ordinal: 0,
        };
        let mut cursor = program.literal_cursor(node).unwrap();
        let mut visitor = NilVisitor(false);
        loop {
            match cursor.resume(&mut visitor, 1).unwrap() {
                SelectedTraceProgramLiteralProgress::Pending { .. } => {}
                SelectedTraceProgramLiteralProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_capacity(required).unwrap();
                }
                SelectedTraceProgramLiteralProgress::Ready { work_charged } => {
                    assert!(work_charged <= 1);
                    break;
                }
            }
        }
        assert!(visitor.0);
    }
}

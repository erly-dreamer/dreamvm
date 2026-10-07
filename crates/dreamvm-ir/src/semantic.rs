//! Owned per-function semantic facts for compiler consumers.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fmt;
use std::mem::size_of;
use std::num::NonZeroU32;
use std::ops::Range;

use erly_symbols::Mfa;
use thiserror::Error;

use crate::{
    BeamSourceIdentity, BsMatchCommand, BsStartMode, DreamModule, FReg, FunctionIr, Instruction,
    Label, Operand, Register, SyntheticModuleGeneration,
};

/// Source-stable semantic identity of one lowered module.
///
/// Raw modules are identified by their exact input digest, which deliberately
/// compares equal across independent VM loads of the same bytes. Synthetic
/// modules carry the discriminator already stored in
/// [`crate::ModuleMetadata`]. This identity may key reusable semantic analysis,
/// but cannot identify or recover VM-local executable material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModuleSemanticIdentity {
    source: BeamSourceIdentity,
    synthetic_generation: Option<SyntheticModuleGeneration>,
}

impl ModuleSemanticIdentity {
    /// Exact source identity carried by the module.
    pub const fn source(self) -> BeamSourceIdentity {
        self.source
    }

    /// Process-local discriminator for a synthetic module.
    pub const fn synthetic_generation(self) -> Option<SyntheticModuleGeneration> {
        self.synthetic_generation
    }
}

/// Source-stable identity of one function within a semantic module source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FunctionSourceIdentity {
    /// Owning module's source-stable semantic identity.
    pub module: ModuleSemanticIdentity,
    /// Canonical function entry label.
    pub entry: Label,
}

/// Module-global lowered instruction offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstructionOffset(usize);

impl InstructionOffset {
    /// Wrap a module-global instruction index.
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Return the module-global instruction index.
    pub const fn index(self) -> usize {
        self.0
    }
}

impl From<usize> for InstructionOffset {
    fn from(value: usize) -> Self {
        Self(value)
    }
}

impl From<InstructionOffset> for usize {
    fn from(value: InstructionOffset) -> Self {
        value.0
    }
}

impl fmt::Display for InstructionOffset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Exact source identity of one lowered instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstructionSource {
    /// Owning function generation.
    pub function: FunctionSourceIdentity,
    /// Module-global lowered offset.
    pub offset: InstructionOffset,
}

/// Exact semantic location within one lowered instruction.
///
/// This is the canonical source and target identity for statepoint-local
/// control actions. Whole-instruction actions use [`InstructionSubsite::Instruction`];
/// internal actions retain the exact command or conditional construction site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstructionSite {
    instruction: InstructionSource,
    subsite: InstructionSubsite,
}

impl InstructionSite {
    /// Name one exact instruction and subsite.
    pub const fn new(instruction: InstructionSource, subsite: InstructionSubsite) -> Self {
        Self {
            instruction,
            subsite,
        }
    }

    /// Name the whole-instruction site for one source.
    pub const fn instruction(instruction: InstructionSource) -> Self {
        Self::new(instruction, InstructionSubsite::Instruction)
    }

    /// Return the containing instruction identity.
    pub const fn source(self) -> InstructionSource {
        self.instruction
    }

    /// Return the module-global instruction offset.
    pub const fn offset(self) -> InstructionOffset {
        self.instruction.offset
    }

    /// Return the owning function generation.
    pub const fn function(self) -> FunctionSourceIdentity {
        self.instruction.function
    }

    /// Return the exact instruction-local subsite.
    pub const fn subsite(self) -> InstructionSubsite {
        self.subsite
    }
}

/// Logical stack-frame shape before an instruction executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameState {
    /// No Y-register frame is open.
    NoFrame,
    /// A frame with exactly `slots` addressable Y registers is open.
    Open {
        /// Number of logical Y-register slots.
        slots: u16,
    },
}

/// Kind of BEAM exception handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandlerKind {
    /// `catch` handler.
    Catch,
    /// `try` handler.
    Try,
}

/// Nearest active exception handler before an instruction executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandlerState {
    /// Handler kind.
    pub kind: HandlerKind,
    /// Resolved handler entry offset.
    pub target: InstructionOffset,
    /// Current logical Y-register containing the handler tag.
    pub tag: u16,
    /// Frame shape restored when an exception reaches this handler.
    pub restore_frame: FrameState,
}

/// Reachable structural state before one instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstructionState {
    /// Current logical frame shape.
    pub frame: FrameState,
    /// Nearest active handler, if any.
    pub active_handler: Option<HandlerState>,
}

/// Subsite within a lowered instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstructionSubsite {
    /// The instruction as a whole.
    Instruction,
    /// One command within a combined `bs_match` instruction.
    BsMatchCommand(u32),
    /// Conditional stacktrace materialization within `catch_end`.
    CatchEndStacktrace,
    /// Conditional `{'EXIT', Reason}` construction within `catch_end`.
    CatchEndExitTuple,
}

/// Logical reason a compiler must preserve live terms at a statepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointReason {
    /// The operation may request garbage collection.
    GarbageCollection,
    /// A BEAM call crosses a runtime execution boundary.
    Call,
    /// A BIF or other unresolved runtime helper is opaque to this IR layer.
    OpaqueRuntime,
    /// The process may suspend and later resume.
    Suspension,
    /// A mailbox mutation becomes externally observable.
    MailboxCommit,
    /// A send becomes externally observable.
    SendCommit,
}

/// Root contract supplied by BEAM semantics at a compiler statepoint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StatepointRoots {
    /// The opcode carries no independent root contract.
    ///
    /// Backends must derive the complete root set from their own dataflow.
    BackendDataflow,
    /// The opcode declares the exact live prefix `X(0)..X(n)`.
    LiveXPrefix(u32),
    /// The opcode declares an exact, potentially sparse register root set.
    Exact(Vec<Register>),
}

/// One exact liveness input at an instruction or command subsite.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LivenessInput {
    /// Instruction-local site at which values must be available.
    pub subsite: InstructionSubsite,
    /// Why this site is a compiler statepoint input.
    pub reason: StatepointReason,
    /// Authoritative root contract for this statepoint.
    pub roots: StatepointRoots,
}

/// Logical heap operation, independent of any selected heap layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapEffect {
    /// Ensure heap capacity.
    Ensure {
        /// Requested heap words when the opcode states the amount.
        words: Option<u32>,
    },
    /// Consume previously reserved capacity for a logical value.
    Consume(HeapValueKind),
}

/// Kind of logical value constructed on the process heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapValueKind {
    /// Cons cell.
    Cons,
    /// Tuple or tuple-shaped update.
    Tuple,
    /// Map.
    Map,
    /// OTP native record.
    NativeRecord,
    /// Binary or bitstring.
    Binary,
    /// Closure.
    Closure,
    /// Boxed float.
    Float,
    /// Materialized stacktrace.
    Stacktrace,
}

/// Logical frame mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameEffect {
    /// Open a frame, including an explicit zero-slot frame.
    Open {
        /// Number of logical Y-register slots.
        slots: u16,
    },
    /// Close an exact frame.
    Close {
        /// Number of logical Y-register slots.
        slots: u16,
    },
    /// Drop and renumber Y registers.
    Trim {
        /// Number of leading logical slots removed.
        words: u16,
        /// Number of logical slots that remain.
        remaining: u16,
    },
}

/// Logical exception-handler mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandlerEffect {
    /// Install a handler in a Y register.
    Install {
        /// Handler family.
        kind: HandlerKind,
        /// Logical Y-register tag.
        tag: u16,
    },
    /// Consume the nearest handler.
    Consume {
        /// Handler family.
        kind: HandlerKind,
        /// Logical Y-register tag.
        tag: u16,
    },
}

/// Logical mailbox mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MailboxEffect {
    /// Inspect the message at the current save position.
    Inspect,
    /// Advance to the next candidate message.
    Advance,
    /// Remove and commit the selected message.
    Commit,
    /// Reset receive scanning for a resumed or timed-out receive.
    Reset,
}

/// Logical receive-marker mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReceiveMarkerEffect {
    /// Reserve a marker.
    Reserve,
    /// Bind a marker to a reference.
    Bind,
    /// Clear a marker binding.
    Clear,
    /// Use a marker as the receive scan position.
    Use,
}

/// Kind of runtime call made by an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeCallKind {
    /// Static local call.
    Local,
    /// Static external call.
    External,
    /// Dynamic fun call.
    Fun,
    /// Dynamic apply.
    Apply,
    /// Direct BIF invocation.
    Bif,
    /// Send operator.
    Send,
    /// Runtime binary initialization.
    Binary,
    /// Runtime stacktrace materialization.
    Stacktrace,
}

/// Whether an instruction can or must raise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RaiseEffect {
    /// At least one outcome raises.
    May,
    /// Every outcome raises.
    Always,
}

/// One orthogonal semantic effect kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemanticEffectKind {
    /// Heap capacity or construction.
    Heap(HeapEffect),
    /// Frame mutation.
    Frame(FrameEffect),
    /// Handler-stack mutation.
    Handler(HandlerEffect),
    /// Mailbox observation or mutation.
    Mailbox(MailboxEffect),
    /// Receive-marker mutation.
    ReceiveMarker(ReceiveMarkerEffect),
    /// Runtime call boundary.
    RuntimeCall(RuntimeCallKind),
    /// Send becomes externally visible.
    SendCommit,
    /// Process suspension.
    Suspend,
    /// Exception outcome.
    Raise(RaiseEffect),
}

/// One semantic effect at an instruction or command subsite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SemanticEffect {
    /// Instruction-local site at which the effect occurs.
    pub subsite: InstructionSubsite,
    /// Orthogonal logical effect.
    pub kind: SemanticEffectKind,
}

/// Callee identity attached to a call edge.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CallTarget {
    /// Module-local label target.
    Local {
        /// Canonical callee label.
        label: Label,
        /// Number of argument X registers.
        arity: u32,
    },
    /// External MFA target.
    External {
        /// Canonical source-stable target identity.
        target: Mfa,
    },
    /// Direct BIF intercept.
    Bif {
        /// Canonical source-stable target identity.
        target: Mfa,
    },
    /// Dynamic fun target.
    Fun {
        /// Number of visible fun arguments.
        arity: u32,
    },
    /// Dynamic apply target.
    Apply {
        /// Number of applied arguments.
        arity: u32,
    },
}

/// Outcome fact that the lowered IR cannot currently prove by itself.
///
/// These entries are explicit analysis results, not inferred dead code. A
/// compiler may still consume all independent source, use/definition,
/// effect, and liveness facts while declining the dependent transfer or
/// internal-site action.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UnresolvedOutcomeProof {
    /// DREAM split one atomic BEAM tail-call opcode into `Deallocate` and a
    /// tail-call instruction, losing OTP's proof that a no-return target makes
    /// the encoded deallocation operand irrelevant.
    AtomicTailCallDeallocation {
        /// Lowered `Deallocate` offset.
        deallocate_instruction: InstructionOffset,
        /// Adjacent lowered tail-call offset.
        tail_call_instruction: InstructionOffset,
        /// Deallocation operand carried by the source tail-call opcode.
        deallocate_slots: u16,
        /// Known open-frame size before the atomic source opcode.
        open_slots: u16,
        /// Exact source call target.
        target: CallTarget,
    },
    /// The executable IR retained a forward-looking folded UTF command that
    /// the pinned OTP compiler does not emit in a `bs_match` command list.
    /// Exact command-local success and failure actions are therefore unknown.
    FoldedBsMatchUtfCommand {
        /// Lowered `bs_match` instruction.
        instruction: InstructionOffset,
        /// Zero-based command subsite within the instruction.
        command: u32,
    },
    /// One `bs_match` command lacks a command-sequence or outer-site proof
    /// required to treat its runtime helper as an ensured, success-only
    /// operation.
    ///
    /// DREAM can construct executable IR that the pinned OTP validator rejects.
    /// Semantic analysis therefore proves the remaining-bit invariant from the
    /// command list itself instead of trusting compiler provenance.
    UnprovenBsMatchCommand {
        /// Lowered `bs_match` instruction.
        instruction: InstructionOffset,
        /// Zero-based command subsite within the instruction.
        command: u32,
        /// Remaining-bit knowledge immediately before the command.
        remaining: BsMatchRemainingProof,
        /// Exact proof obligation that was not satisfied.
        gap: BsMatchProofGap,
    },
    /// One internal statepoint lacks an outer validator prerequisite that the
    /// current semantic state does not own.
    InternalSitePrerequisiteUnavailable {
        /// Containing lowered instruction.
        instruction: InstructionOffset,
        /// Exact internal statepoint subsite.
        subsite: InstructionSubsite,
        /// Missing validator prerequisite.
        gap: InternalSiteProofGap,
    },
}

/// Analyzer-owned replay of OTP's `Ensured` argument while validating a
/// `bs_match` command list.
///
/// OTP does not interpret this as the runtime bit width of a field. Both
/// ensure commands replace it with their encoded size, and each equality,
/// skip, or fixed extraction subtracts its encoded command size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BsMatchRemainingProof {
    /// An earlier command made the replay unavailable.
    Unproven,
    /// Current validator `Ensured` value.
    Ensured(u64),
}

impl BsMatchRemainingProof {
    fn consume(self, size: u64) -> Option<Self> {
        match self {
            Self::Unproven => None,
            Self::Ensured(remaining) => remaining.checked_sub(size).map(Self::Ensured),
        }
    }
}

/// Missing outer validator authority for an internal statepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InternalSiteProofGap {
    /// The `bs_match` context operand is a literal, which cannot hold a match
    /// context.
    InvalidMatchContextOperand,
    /// Semantic state does not yet carry the outer validator's proof that the
    /// context register contains a match context.
    MatchContextTypeUnavailable,
    /// Semantic state does not yet carry the context's concrete tail unit,
    /// which `get_tail` obtains from the context type rather than its encoded
    /// command unit.
    MatchContextTailUnitUnavailable,
    /// Semantic state tracks frame shape but not OTP's whole-frame
    /// initialized-Y obligation at a potentially allocating site.
    WholeFrameYInitializationUnavailable,
}

/// Exact reason a `bs_match` command cannot receive success-only site facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BsMatchProofGap {
    /// `ensure_at_least` carries a zero context unit.
    InvalidEnsureUnit {
        /// Rejected unit.
        unit: u32,
    },
    /// A literal equality width exceeds the pinned validator's 64-bit form.
    InvalidEqWidth {
        /// Rejected literal width.
        bits: u64,
    },
    /// The validator's current `Ensured` value is smaller than this encoded
    /// command size.
    InsufficientEnsuredBits {
        /// Encoded size subtracted by OTP's command validator.
        required: u64,
    },
    /// The pinned OTP validator accepts only fixed integer sizes in this
    /// command shape; `all` is normalized to `get_tail` before validation.
    VariableBinarySize,
    /// The command's live-X prefix does not retain an X-register match context.
    ContextOutsideLivePrefix {
        /// Match-context X-register index.
        context: u16,
        /// Command live-X prefix length.
        live: u32,
    },
    /// The command live count exceeds the pinned validator's X-register cap.
    InvalidLiveCount {
        /// Rejected live-X prefix length.
        live: u32,
    },
    /// Structural IR cannot yet prove that every X register below `live` is
    /// initialized, as required by OTP `verify_live/2`.
    LivePrefixInitializationUnproven {
        /// Live-X prefix whose initialization needs an independent authority.
        live: u32,
    },
    /// An outer instruction/site prerequisite is unavailable.
    SitePrerequisite {
        /// Exact missing prerequisite.
        gap: InternalSiteProofGap,
    },
    /// An earlier invalid or unsupported command makes the entire suffix
    /// unacceptable to the pinned validator.
    PriorCommandUnresolved {
        /// First command that invalidated the command-list proof.
        command: u32,
    },
}

/// Kind of process resumption represented by an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResumeKind {
    /// A message makes the receive runnable.
    Message,
    /// A receive-after timer expires.
    Timeout,
    /// An opaque runtime operation completes, possibly after trapping.
    RuntimeCompletion,
}

/// Outcome-specific control-flow edge kind.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ControlFlowEdgeKind {
    /// Ordinary successful continuation.
    FallThrough,
    /// Conditional failure target.
    BranchFailure,
    /// `select_val` or `select_tuple_arity` case target.
    SelectCase {
        /// Zero-based case-table position.
        index: u32,
    },
    /// Default select target.
    SelectDefault,
    /// Unconditional local jump.
    Jump,
    /// Returning call completion.
    CallReturn {
        /// Callee identity.
        target: CallTarget,
    },
    /// Tail transfer out of this function.
    TailTransfer {
        /// Callee or shared-code target identity.
        target: CallTarget,
    },
    /// Function return.
    Return,
    /// Exception transfer to the nearest local handler.
    ExceptionToHandler {
        /// Handler family receiving the exception.
        kind: HandlerKind,
    },
    /// Exception escapes this function.
    ExceptionEscape,
    /// Resume after a scheduling or runtime boundary.
    Resume {
        /// Resumption trigger.
        kind: ResumeKind,
    },
}

/// Logical X-register invalidation on an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XRegisterClobber {
    /// Preserve all X registers not explicitly defined.
    Preserve,
    /// Invalidate every X register with index at least `first`.
    From(u32),
}

/// Logical float-register invalidation on an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatRegisterClobber {
    /// Preserve all float registers not explicitly defined.
    Preserve,
    /// Invalidate the complete float-register bank.
    All,
}

/// Exact Y-register relation across exception-frame restoration.
///
/// Semantic analysis is the sole constructor. The relation records the
/// logical frame immediately before the exception edge and the larger frame
/// restored at its handler target. If `d = restored_slots - source_slots`, a
/// target-side `Y(t)` maps to source-side `Y(t - d)` exactly when
/// `d <= t < restored_slots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameRestore {
    source_slots: u16,
    restored_slots: u16,
}

impl FrameRestore {
    fn new(source_slots: u16, restored_slots: u16) -> Option<Self> {
        (source_slots <= restored_slots).then_some(Self {
            source_slots,
            restored_slots,
        })
    }

    /// Number of logical Y registers immediately before the exception edge.
    pub const fn source_slots(self) -> u16 {
        self.source_slots
    }

    /// Number of logical Y registers after restoration at the handler target.
    pub const fn restored_slots(self) -> u16 {
        self.restored_slots
    }

    /// Leading restored slots absent from the pre-edge source frame.
    pub const fn trimmed_slots(self) -> u16 {
        self.restored_slots - self.source_slots
    }

    /// Map one target-side Y-register index back to its exact source index.
    ///
    /// Returns `None` for a leading slot removed by trimming or an index
    /// outside the restored target frame.
    pub const fn source_y(self, target: u16) -> Option<u16> {
        if target >= self.restored_slots {
            return None;
        }
        target.checked_sub(self.trimmed_slots())
    }
}

/// Logical frame transfer on an edge.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FrameTransfer {
    /// Preserve the current frame shape.
    Preserve,
    /// Open a frame.
    Open {
        /// Number of logical Y-register slots.
        slots: u16,
    },
    /// Close an exact frame.
    Close {
        /// Number of logical Y-register slots.
        slots: u16,
    },
    /// Drop and renumber Y-register slots.
    Trim {
        /// Number of leading logical slots removed.
        words: u16,
        /// Number of logical slots that remain.
        remaining: u16,
    },
    /// Restore the frame saved by an exception handler.
    Restore(FrameRestore),
    /// Frame transfer depends on a source-level outcome proof not retained by
    /// the current executable IR.
    ProofDependent {
        /// Exact missing proof and source provenance.
        proof: UnresolvedOutcomeProof,
    },
}

/// Complete logical register and frame transfer for one CFG edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalRegisterTransfer {
    term_definitions: Box<[Register]>,
    float_definitions: Box<[FReg]>,
    /// Incoming X-register invalidation; explicit definitions then establish
    /// the values listed by [`Self::term_definitions`].
    pub x_clobber: XRegisterClobber,
    /// Incoming float-register invalidation; explicit definitions then
    /// establish the values listed by [`Self::float_definitions`].
    pub float_clobber: FloatRegisterClobber,
    /// Frame mutation on this edge.
    pub frame: FrameTransfer,
}

impl LogicalRegisterTransfer {
    /// Exact logical term-register definitions on this outcome.
    pub fn term_definitions(&self) -> &[Register] {
        &self.term_definitions
    }

    /// Exact logical float-register definitions on this outcome.
    pub fn float_definitions(&self) -> &[FReg] {
        &self.float_definitions
    }
}

/// One outcome-specific edge in a function CFG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlFlowEdge {
    /// Source instruction.
    pub source: InstructionOffset,
    /// Target instruction, or `None` for a function exit.
    pub target: Option<InstructionOffset>,
    /// Semantic outcome represented by the edge.
    pub kind: ControlFlowEdgeKind,
    /// Logical value and frame transfer on the edge.
    pub transfer: LogicalRegisterTransfer,
}

/// One exact source/subsite-attributed semantic control action.
///
/// Whole-instruction compiler actions and internal statepoint actions share
/// this representation so a source or target subsite cannot disagree with a
/// parallel instruction-only location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionAction {
    /// Exact semantic site whose outcome performs this action.
    pub source: InstructionSite,
    /// Exact semantic target, or `None` when the action exits the function.
    pub target: Option<InstructionSite>,
    /// Exact semantic outcome.
    pub kind: ControlFlowEdgeKind,
    /// Logical register and frame transfer on this outcome.
    pub transfer: LogicalRegisterTransfer,
}

/// Exact structural state and actions at one internal instruction subsite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionSubsiteFacts {
    site: InstructionSite,
    pre_state: InstructionState,
    actions: Box<[ExecutionAction]>,
}

impl InstructionSubsiteFacts {
    /// Return the exact source and subsite identity.
    pub const fn site(&self) -> InstructionSite {
        self.site
    }

    /// Return the exact frame and nearest handler before this subsite.
    pub const fn pre_state(&self) -> InstructionState {
        self.pre_state
    }

    /// Return all exact semantic outcomes from this subsite.
    pub fn actions(&self) -> &[ExecutionAction] {
        &self.actions
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        site: InstructionSite,
        pre_state: InstructionState,
        actions: Box<[ExecutionAction]>,
    ) -> Self {
        Self {
            site,
            pre_state,
            actions,
        }
    }

    #[cfg(test)]
    pub(crate) fn replace_first_action_source_for_test(&mut self, source: InstructionSite) {
        self.actions
            .first_mut()
            .expect("test subsite has an action")
            .source = source;
    }
}

/// Owned semantic facts for one instruction in a canonical function range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFacts {
    /// Exact instruction source identity.
    pub source: InstructionSource,
    /// Reachability and exact pre-instruction structural state when known.
    pub reachability: InstructionReachability,
    term_uses: Box<[Register]>,
    term_definitions: Box<[Register]>,
    float_uses: Box<[FReg]>,
    float_definitions: Box<[FReg]>,
    effects: Box<[SemanticEffect]>,
    liveness_inputs: Box<[LivenessInput]>,
    internal_subsites: Box<[InstructionSubsiteFacts]>,
}

impl InstructionFacts {
    /// Exact logical term-register reads, including implicit call operands.
    /// Operand order and repeated reads are preserved.
    pub fn term_uses(&self) -> &[Register] {
        &self.term_uses
    }

    /// Exact logical term-register definitions across successful outcomes.
    /// Definition order and repeated destinations are preserved.
    pub fn term_definitions(&self) -> &[Register] {
        &self.term_definitions
    }

    /// Exact logical float-register reads.
    /// Operand order and repeated reads are preserved.
    pub fn float_uses(&self) -> &[FReg] {
        &self.float_uses
    }

    /// Exact logical float-register definitions across successful outcomes.
    /// Definition order and repeated destinations are preserved.
    pub fn float_definitions(&self) -> &[FReg] {
        &self.float_definitions
    }

    /// Orthogonal semantic effects in execution order.
    pub fn effects(&self) -> &[SemanticEffect] {
        &self.effects
    }

    /// Exact statepoint and GC liveness inputs.
    pub fn liveness_inputs(&self) -> &[LivenessInput] {
        &self.liveness_inputs
    }

    /// Exact structural state and actions for internal statepoint subsites.
    pub fn internal_subsites(&self) -> &[InstructionSubsiteFacts] {
        &self.internal_subsites
    }

    /// Whether the instruction is reachable from the function entry.
    pub const fn is_reachable(&self) -> bool {
        !matches!(&self.reachability, InstructionReachability::Unreachable)
    }

    /// Exact pre-instruction state when structural propagation is complete.
    pub const fn pre_state(&self) -> Option<&InstructionState> {
        match &self.reachability {
            InstructionReachability::Reachable(state) => Some(state),
            InstructionReachability::Unreachable
            | InstructionReachability::ProofDependent { .. } => None,
        }
    }
}

/// Reachability status of one instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstructionReachability {
    /// No CFG path from the function entry reaches this instruction.
    Unreachable,
    /// Reachable with a complete structural pre-state.
    Reachable(InstructionState),
    /// Reachable, but its frame pre-state depends on a missing outcome proof.
    ProofDependent {
        /// Exact missing proof and source provenance.
        proof: UnresolvedOutcomeProof,
    },
}

/// Owned CFG and semantic facts for one lowered function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionFacts {
    /// Source-stable function identity.
    pub source: FunctionSourceIdentity,
    /// Canonical module, function, and arity identity.
    pub function: Mfa,
    range: Range<InstructionOffset>,
    instructions: Box<[InstructionFacts]>,
    edges: Box<[ControlFlowEdge]>,
    unresolved_outcomes: Box<[UnresolvedOutcomeProof]>,
}

impl FunctionFacts {
    /// Canonical half-open module-global instruction range.
    pub fn instruction_range(&self) -> Range<InstructionOffset> {
        self.range.clone()
    }

    /// Facts for every instruction in the canonical range, including dead code.
    pub fn instructions(&self) -> &[InstructionFacts] {
        &self.instructions
    }

    /// All reachable outcome-specific CFG edges, ordered by source offset.
    pub fn edges(&self) -> &[ControlFlowEdge] {
        &self.edges
    }

    /// Source-level outcome proofs required to complete structural analysis.
    pub fn unresolved_outcomes(&self) -> &[UnresolvedOutcomeProof] {
        &self.unresolved_outcomes
    }

    /// Find facts by module-global offset.
    pub fn instruction(&self, offset: InstructionOffset) -> Option<&InstructionFacts> {
        let local = offset.index().checked_sub(self.range.start.index())?;
        self.instructions.get(local)
    }
}

/// Structural reason a reachable function cannot be analyzed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AnalysisError {
    /// Function entry did not have a canonical range.
    #[error("function entry label {entry:?} has no canonical instruction range")]
    MissingFunctionRange {
        /// Unresolved function entry label.
        entry: Label,
    },
    /// A reachable instruction falls beyond the function range.
    #[error("instruction {instruction} falls through beyond its function range")]
    MissingFallThrough {
        /// Last reachable instruction in the range.
        instruction: InstructionOffset,
    },
    /// A control-flow label does not resolve within this function.
    #[error("instruction {instruction} targets non-local label {label:?}")]
    NonLocalControlTarget {
        /// Branching instruction.
        instruction: InstructionOffset,
        /// Non-local label operand.
        label: Label,
    },
    /// A static call does not name a canonical function with matching arity.
    #[error("instruction {instruction} has invalid static call target {target:?}")]
    InvalidCallTarget {
        /// Calling instruction.
        instruction: InstructionOffset,
        /// Unresolved or arity-incompatible target.
        target: CallTarget,
    },
    /// A Y register is accessed without a compatible open frame.
    #[error("instruction {instruction} accesses Y({register}) with frame {frame:?}")]
    InvalidYRegister {
        /// Instruction using or defining the register.
        instruction: InstructionOffset,
        /// Logical Y-register index.
        register: u16,
        /// Frame shape at the access.
        frame: FrameState,
    },
    /// An instruction requires no open frame.
    #[error("instruction {instruction} requires NoFrame, found {actual:?}")]
    ExpectedNoFrame {
        /// Instruction requiring `NoFrame`.
        instruction: InstructionOffset,
        /// Actual open-frame shape.
        actual: FrameState,
    },
    /// An instruction requires an open frame.
    #[error("instruction {instruction} requires an open frame, found NoFrame")]
    ExpectedOpenFrame {
        /// Instruction requiring an open frame.
        instruction: InstructionOffset,
    },
    /// An exact frame-size operand does not match the current frame.
    #[error("instruction {instruction} expects {expected} frame slots, found {actual}")]
    WrongFrameSize {
        /// Instruction carrying the exact size operand.
        instruction: InstructionOffset,
        /// Encoded frame size.
        expected: u16,
        /// Actual logical frame size.
        actual: u16,
    },
    /// A trim shape does not consume the complete current frame shape.
    #[error(
        "instruction {instruction} trims {words} words with {remaining} remaining from {actual} slots"
    )]
    InvalidTrim {
        /// Offending trim instruction.
        instruction: InstructionOffset,
        /// Encoded removed-slot count.
        words: u16,
        /// Encoded remaining-slot count.
        remaining: u16,
        /// Actual logical frame size.
        actual: u16,
    },
    /// Handler installation or consumption does not match the handler stack.
    #[error("instruction {instruction} has incompatible {kind:?} handler tag Y({tag})")]
    HandlerMismatch {
        /// Offending handler instruction.
        instruction: InstructionOffset,
        /// Expected handler family.
        kind: HandlerKind,
        /// Encoded logical Y-register tag.
        tag: u16,
    },
    /// A frame exit or tail transfer leaves a local handler active.
    #[error("instruction {instruction} exits while an exception handler is active")]
    ActiveHandlerAtExit {
        /// Offending exit instruction.
        instruction: InstructionOffset,
    },
    /// Incoming structural states disagree at a reachable join.
    #[error("incompatible frame or handler states join at instruction {target}")]
    IncompatibleJoin {
        /// Join target with incompatible incoming states.
        target: InstructionOffset,
    },
    /// Retained source-opcode provenance disagrees with the executable IR.
    #[error("instruction {instruction} has malformed lowering provenance")]
    MalformedLoweringProvenance {
        /// Offending lowered instruction.
        instruction: InstructionOffset,
    },
    /// A numeric offset or subsite cannot be represented by the public facts.
    #[error("semantic fact index exceeds its supported range")]
    IndexOverflow,
    /// Collector-safety analysis would exceed its bounded workspace.
    #[error("collector-safety analysis exceeds its bounded workspace")]
    CollectorSafetyResourceLimit,
}

fn whole_instruction_effect(kind: SemanticEffectKind) -> SemanticEffect {
    SemanticEffect {
        subsite: InstructionSubsite::Instruction,
        kind,
    }
}

fn whole_instruction_input(reason: StatepointReason, roots: StatepointRoots) -> LivenessInput {
    LivenessInput {
        subsite: InstructionSubsite::Instruction,
        reason,
        roots,
    }
}

fn visit_raise_for_fail(fail: Label, visit: &mut impl FnMut(SemanticEffect)) {
    if fail == Label::NO_FAIL {
        visit(whole_instruction_effect(SemanticEffectKind::Raise(
            RaiseEffect::May,
        )));
    }
}

impl DreamModule {
    /// Return the canonical source-stable identity of this module.
    pub fn semantic_identity(&self) -> ModuleSemanticIdentity {
        let source = self.metadata.source_identity;
        let synthetic_generation = match source {
            BeamSourceIdentity::RawBeam(_) => None,
            BeamSourceIdentity::Synthetic => Some(self.metadata.synthetic_generation),
        };
        ModuleSemanticIdentity {
            source,
            synthetic_generation,
        }
    }
}

impl Instruction {
    /// Visit every orthogonal logical effect of this instruction.
    ///
    /// Effects describe BEAM semantics and remain independent of physical term
    /// storage, root placement, compiler actions, and statepoint layouts.
    pub fn visit_semantic_effects(
        &self,
        module: &DreamModule,
        visit: &mut impl FnMut(SemanticEffect),
    ) {
        let mut emit = |kind| visit(whole_instruction_effect(kind));
        match self {
            Instruction::Allocate { stack_need, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure {
                    words: Some(0),
                }));
                emit(SemanticEffectKind::Frame(FrameEffect::Open {
                    slots: *stack_need,
                }));
            }
            Instruction::AllocateHeap {
                stack_need,
                heap_need,
                ..
            } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure {
                    words: Some(*heap_need),
                }));
                emit(SemanticEffectKind::Frame(FrameEffect::Open {
                    slots: *stack_need,
                }));
            }
            Instruction::Deallocate { n } => {
                emit(SemanticEffectKind::Frame(FrameEffect::Close { slots: *n }));
            }
            Instruction::Trim { words, remaining } => {
                emit(SemanticEffectKind::Frame(FrameEffect::Trim {
                    words: *words,
                    remaining: *remaining,
                }));
            }
            Instruction::TestHeap { heap_need, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure {
                    words: Some(*heap_need),
                }));
            }
            Instruction::PutList { .. } => emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                HeapValueKind::Cons,
            ))),
            Instruction::PutTuple { .. } | Instruction::UpdateRecord { .. } => emit(
                SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Tuple)),
            ),
            Instruction::MakeFun3(_) => emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                HeapValueKind::Closure,
            ))),
            Instruction::FmoveFromFReg { .. } => emit(SemanticEffectKind::Heap(
                HeapEffect::Consume(HeapValueKind::Float),
            )),
            Instruction::BuildStacktrace => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Stacktrace,
                )));
            }
            Instruction::PutMapAssoc { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Map,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::PutMapExact { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Map,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::PutRecord { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::NativeRecord,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::GcBif1 { fail, .. }
            | Instruction::GcBif2 { fail, .. }
            | Instruction::GcBif3 { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::Bif1 { fail, .. }
            | Instruction::Bif2 { fail, .. }
            | Instruction::Bif3 { fail, .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::Bif0 { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
            }
            Instruction::Call { .. } | Instruction::CallOnly { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Local));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::CallExt { .. } | Instruction::CallExtOnly { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::External));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::NifStartBifIntercept { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Fun));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Apply { .. } | Instruction::ApplyLast { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Apply));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Send => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Send));
                emit(SemanticEffectKind::SendCommit);
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::LoopRec { .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Inspect));
            }
            Instruction::LoopRecEnd { .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Advance));
            }
            Instruction::RemoveMessage => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Commit));
            }
            Instruction::Wait { .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Reset));
                emit(SemanticEffectKind::Suspend);
            }
            Instruction::WaitTimeout { timeout, .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Reset));
                emit(SemanticEffectKind::Suspend);
                if timeout_can_raise(Some(module), timeout) {
                    emit(SemanticEffectKind::Raise(RaiseEffect::May));
                }
            }
            Instruction::Timeout => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Reset));
            }
            Instruction::Catch { y, .. } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Install {
                    kind: HandlerKind::Catch,
                    tag: *y,
                }))
            }
            Instruction::Try { y, .. } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Install {
                    kind: HandlerKind::Try,
                    tag: *y,
                }))
            }
            Instruction::CatchEnd { y } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Consume {
                    kind: HandlerKind::Catch,
                    tag: *y,
                }));
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    kind: SemanticEffectKind::RuntimeCall(RuntimeCallKind::Stacktrace),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Stacktrace)),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: Some(3) }),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Tuple)),
                });
            }
            Instruction::TryCase { y } | Instruction::TryEnd { y } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Consume {
                    kind: HandlerKind::Try,
                    tag: *y,
                }))
            }
            Instruction::RecvMarkerReserve { .. } => emit(SemanticEffectKind::ReceiveMarker(
                ReceiveMarkerEffect::Reserve,
            )),
            Instruction::RecvMarkerBind { .. } => {
                emit(SemanticEffectKind::ReceiveMarker(ReceiveMarkerEffect::Bind))
            }
            Instruction::RecvMarkerClear { .. } => emit(SemanticEffectKind::ReceiveMarker(
                ReceiveMarkerEffect::Clear,
            )),
            Instruction::RecvMarkerUse { .. } => {
                emit(SemanticEffectKind::ReceiveMarker(ReceiveMarkerEffect::Use))
            }
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Branch(fail),
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Branch(fail),
                ..
            } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsStartMatch4 {
                mode: BsStartMode::NoFail,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::NoFail,
                ..
            } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                // The loader does not yet carry OTP's validator proof, so
                // compiler consumers must conservatively retain the
                // malformed-source exception path.
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Resume,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Resume,
                ..
            } => {}
            Instruction::BsGetInteger2 { fail, .. }
            | Instruction::BsGetFloat2 { fail, .. }
            | Instruction::BsGetBinary2 { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsGetTail { .. } | Instruction::BsGetPosition { .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
            }
            Instruction::BsMatch { fail, commands, .. } => {
                for (index, command) in commands.iter().enumerate() {
                    if matches!(command, BsMatchCommand::NeverMatches) {
                        break;
                    }
                    if bs_match_live(command).is_none() {
                        continue;
                    }
                    let Ok(index) = u32::try_from(index) else {
                        debug_assert!(false, "bs_match command index exceeds u32");
                        break;
                    };
                    visit(SemanticEffect {
                        subsite: InstructionSubsite::BsMatchCommand(index),
                        kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
                    });
                }
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsCreateBin { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Binary,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsSkipBits2 { fail, .. }
            | Instruction::BsTestTail2 { fail, .. }
            | Instruction::BsMatchString { fail, .. }
            | Instruction::BsGetUtf8 { fail, .. }
            | Instruction::BsGetUtf16 { fail, .. }
            | Instruction::BsGetUtf32 { fail, .. }
            | Instruction::BsSkipUtf8 { fail, .. }
            | Instruction::BsSkipUtf16 { fail, .. }
            | Instruction::BsSkipUtf32 { fail, .. } => visit_raise_for_fail(*fail, visit),
            Instruction::BsInitWritable => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Binary));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Binary,
                )));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Fconv { .. } => {
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Fadd { fail, .. }
            | Instruction::Fsub { fail, .. }
            | Instruction::Fmul { fail, .. }
            | Instruction::Fdiv { fail, .. } => visit_raise_for_fail(*fail, visit),
            Instruction::RawRaise => {
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::CaseEnd { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Raise { .. }
            | Instruction::Badmatch { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {
                emit(SemanticEffectKind::Raise(RaiseEffect::Always));
            }
            Instruction::IsEqExact { fail, .. }
            | Instruction::IsGe { fail, .. }
            | Instruction::IsLt { fail, .. }
            | Instruction::IsInteger { fail, .. }
            | Instruction::IsAtom { fail, .. }
            | Instruction::IsTaggedTuple { fail, .. }
            | Instruction::IsPid { fail, .. }
            | Instruction::IsList { fail, .. }
            | Instruction::IsNil { fail, .. }
            | Instruction::IsAnyNativeRecord { fail, .. }
            | Instruction::IsNativeRecord { fail, .. }
            | Instruction::GetRecordElements { fail, .. }
            | Instruction::IsRecordAccessible { fail, .. }
            | Instruction::GetRecordField { fail, .. }
            | Instruction::GetMapElements { fail, .. }
            | Instruction::HasMapFields { fail, .. }
            | Instruction::IsMap { fail, .. }
            | Instruction::IsTuple { fail, .. }
            | Instruction::IsNonemptyList { fail, .. }
            | Instruction::TestArity { fail, .. }
            | Instruction::IsNeExact { fail, .. }
            | Instruction::IsEq { fail, .. }
            | Instruction::IsNe { fail, .. }
            | Instruction::IsFloat { fail, .. }
            | Instruction::IsNumber { fail, .. }
            | Instruction::IsReference { fail, .. }
            | Instruction::IsPort { fail, .. }
            | Instruction::IsBinary { fail, .. }
            | Instruction::IsFunction { fail, .. }
            | Instruction::IsFunction2 { fail, .. }
            | Instruction::IsBoolean { fail, .. }
            | Instruction::IsBitstring { fail, .. } => visit_raise_for_fail(*fail, visit),
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Return
            | Instruction::SelectVal { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::Swap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::Jump { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::Fnegate { .. } => {}
        }
    }

    /// Visit every exact GC or statepoint liveness input for this instruction.
    pub fn visit_liveness_inputs(&self, visit: &mut impl FnMut(LivenessInput)) {
        match self {
            Instruction::Allocate { live, .. } | Instruction::AllocateHeap { live, .. } => {
                visit(whole_instruction_input(
                    StatepointReason::GarbageCollection,
                    StatepointRoots::LiveXPrefix(u32::from(*live)),
                ))
            }
            Instruction::TestHeap { live, .. }
            | Instruction::PutMapAssoc { live, .. }
            | Instruction::PutMapExact { live, .. }
            | Instruction::PutRecord { live, .. }
            | Instruction::BsGetTail { live, .. }
            | Instruction::BsGetInteger2 { live, .. }
            | Instruction::BsGetFloat2 { live, .. }
            | Instruction::BsGetBinary2 { live, .. }
            | Instruction::BsGetPosition { live, .. }
            | Instruction::BsCreateBin { live, .. } => visit(whole_instruction_input(
                StatepointReason::GarbageCollection,
                StatepointRoots::LiveXPrefix(*live),
            )),
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
                live,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
                live,
                ..
            } => visit(whole_instruction_input(
                StatepointReason::GarbageCollection,
                StatepointRoots::LiveXPrefix(*live),
            )),
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Resume,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Resume,
                ..
            } => {}
            Instruction::GcBif1 { live, .. }
            | Instruction::GcBif2 { live, .. }
            | Instruction::GcBif3 { live, .. } => visit(whole_instruction_input(
                StatepointReason::OpaqueRuntime,
                StatepointRoots::LiveXPrefix(*live),
            )),
            Instruction::BsMatch { commands, .. } => {
                for (index, command) in commands.iter().enumerate() {
                    if matches!(command, BsMatchCommand::NeverMatches) {
                        break;
                    }
                    let Some(live) = bs_match_live(command) else {
                        continue;
                    };
                    let Ok(index) = u32::try_from(index) else {
                        debug_assert!(false, "bs_match command index exceeds u32");
                        break;
                    };
                    visit(LivenessInput {
                        subsite: InstructionSubsite::BsMatchCommand(index),
                        reason: StatepointReason::GarbageCollection,
                        roots: StatepointRoots::LiveXPrefix(live),
                    });
                }
            }
            Instruction::BuildStacktrace => visit(whole_instruction_input(
                StatepointReason::GarbageCollection,
                StatepointRoots::LiveXPrefix(1),
            )),
            Instruction::CatchEnd { .. } => {
                visit(LivenessInput {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    reason: StatepointReason::OpaqueRuntime,
                    roots: StatepointRoots::Exact(vec![Register::X(1), Register::X(2)]),
                });
                visit(LivenessInput {
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    reason: StatepointReason::GarbageCollection,
                    roots: StatepointRoots::Exact(vec![Register::X(1)]),
                });
            }
            Instruction::Call { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::Apply { .. }
            | Instruction::ApplyLast { .. }
            | Instruction::NifStartBifIntercept { .. } => {
                visit(whole_instruction_input(
                    StatepointReason::Call,
                    StatepointRoots::BackendDataflow,
                ));
            }
            Instruction::Bif1 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::BsInitWritable
            | Instruction::RawRaise => visit(whole_instruction_input(
                StatepointReason::OpaqueRuntime,
                StatepointRoots::BackendDataflow,
            )),
            Instruction::Wait { .. } | Instruction::WaitTimeout { .. } => {
                visit(whole_instruction_input(
                    StatepointReason::Suspension,
                    StatepointRoots::BackendDataflow,
                ))
            }
            Instruction::RemoveMessage | Instruction::Timeout => visit(whole_instruction_input(
                StatepointReason::MailboxCommit,
                StatepointRoots::BackendDataflow,
            )),
            Instruction::Send => visit(whole_instruction_input(
                StatepointReason::SendCommit,
                StatepointRoots::BackendDataflow,
            )),
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Bif0 { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Return
            | Instruction::IsEqExact { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. }
            | Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
            | Instruction::SelectVal { .. }
            | Instruction::PutList { .. }
            | Instruction::PutTuple { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::IsTaggedTuple { .. }
            | Instruction::IsPid { .. }
            | Instruction::IsList { .. }
            | Instruction::IsNil { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::Swap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::LoopRec { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::Jump { .. }
            | Instruction::CaseEnd { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::GetMapElements { .. }
            | Instruction::HasMapFields { .. }
            | Instruction::IsMap { .. }
            | Instruction::IsTuple { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::Trim { .. }
            | Instruction::UpdateRecord { .. }
            | Instruction::IsNonemptyList { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Catch { .. }
            | Instruction::Try { .. }
            | Instruction::TryCase { .. }
            | Instruction::TryEnd { .. }
            | Instruction::Raise { .. }
            | Instruction::MakeFun3(_)
            | Instruction::TestArity { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsSkipBits2 { .. }
            | Instruction::BsTestTail2 { .. }
            | Instruction::BsMatchString { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsGetUtf8 { .. }
            | Instruction::BsGetUtf16 { .. }
            | Instruction::BsGetUtf32 { .. }
            | Instruction::BsSkipUtf8 { .. }
            | Instruction::BsSkipUtf16 { .. }
            | Instruction::BsSkipUtf32 { .. }
            | Instruction::Fconv { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::FmoveFromFReg { .. }
            | Instruction::Fadd { .. }
            | Instruction::Fsub { .. }
            | Instruction::Fmul { .. }
            | Instruction::Fdiv { .. }
            | Instruction::Fnegate { .. }
            | Instruction::IsNeExact { .. }
            | Instruction::IsEq { .. }
            | Instruction::IsNe { .. }
            | Instruction::IsFloat { .. }
            | Instruction::IsNumber { .. }
            | Instruction::IsReference { .. }
            | Instruction::IsPort { .. }
            | Instruction::IsBinary { .. }
            | Instruction::IsFunction { .. }
            | Instruction::IsFunction2 { .. }
            | Instruction::IsBoolean { .. }
            | Instruction::Badmatch { .. }
            | Instruction::IsBitstring { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {}
        }
    }
}

fn bs_match_live(command: &BsMatchCommand) -> Option<u32> {
    match command {
        BsMatchCommand::Integer { live, .. }
        | BsMatchCommand::Binary { live, .. }
        | BsMatchCommand::GetTail { live, .. }
        | BsMatchCommand::Utf8 { live, .. }
        | BsMatchCommand::Utf16 { live, .. }
        | BsMatchCommand::Utf32 { live, .. } => Some(*live),
        BsMatchCommand::NeverMatches
        | BsMatchCommand::EnsureAtLeast { .. }
        | BsMatchCommand::EnsureExactly { .. }
        | BsMatchCommand::Eq { .. }
        | BsMatchCommand::Skip { .. } => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeoutOutcomes {
    Message,
    MessageAndTimeout,
    MessageAndException,
    MessageTimeoutAndException,
}

fn timeout_outcomes(module: Option<&DreamModule>, timeout: &Operand) -> TimeoutOutcomes {
    let Operand::Literal(timeout) = timeout else {
        return TimeoutOutcomes::MessageTimeoutAndException;
    };
    match timeout.as_ref() {
        crate::ModuleValue::Atom(atom)
            if module
                .and_then(|module| module.atom(*atom))
                .is_some_and(|atom| atom.as_str() == "infinity") =>
        {
            TimeoutOutcomes::Message
        }
        crate::ModuleValue::Small(value)
            if (0..=crate::MAX_RECEIVE_TIMEOUT_MS as i64).contains(value) =>
        {
            TimeoutOutcomes::MessageAndTimeout
        }
        _ => TimeoutOutcomes::MessageAndException,
    }
}

fn timeout_can_raise(module: Option<&DreamModule>, timeout: &Operand) -> bool {
    matches!(
        timeout_outcomes(module, timeout),
        TimeoutOutcomes::MessageAndException | TimeoutOutcomes::MessageTimeoutAndException
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenFrame {
    slots: u16,
    removed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InternalFrameState {
    NoFrame,
    Open(OpenFrame),
}

impl InternalFrameState {
    fn public(self) -> FrameState {
        match self {
            Self::NoFrame => FrameState::NoFrame,
            Self::Open(frame) => FrameState::Open { slots: frame.slots },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InternalHandler {
    kind: HandlerKind,
    target: InstructionOffset,
    slot_coordinate: u32,
    restore_frame: OpenFrame,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StructuralState {
    frame: InternalFrameState,
    handlers: Vec<InternalHandler>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PropagatedState {
    Complete(StructuralState),
    ProofDependent(UnresolvedOutcomeProof),
}

impl From<StructuralState> for PropagatedState {
    fn from(state: StructuralState) -> Self {
        Self::Complete(state)
    }
}

impl StructuralState {
    fn entry() -> Self {
        Self {
            frame: InternalFrameState::NoFrame,
            handlers: Vec::new(),
        }
    }

    fn public(&self) -> Result<InstructionState, AnalysisError> {
        let active_handler = self
            .handlers
            .last()
            .map(|handler| public_handler(*handler, self.frame))
            .transpose()?;
        Ok(InstructionState {
            frame: self.frame.public(),
            active_handler,
        })
    }
}

fn public_handler(
    handler: InternalHandler,
    frame: InternalFrameState,
) -> Result<HandlerState, AnalysisError> {
    let InternalFrameState::Open(frame) = frame else {
        return Err(AnalysisError::IndexOverflow);
    };
    let tag = handler
        .slot_coordinate
        .checked_sub(frame.removed)
        .and_then(|tag| u16::try_from(tag).ok())
        .filter(|tag| *tag < frame.slots)
        .ok_or(AnalysisError::IndexOverflow)?;
    Ok(HandlerState {
        kind: handler.kind,
        target: handler.target,
        tag,
        restore_frame: FrameState::Open {
            slots: handler.restore_frame.slots,
        },
    })
}

struct Outcome {
    edge: ControlFlowEdge,
    target_state: Option<PropagatedState>,
}

type InternalSubsiteAnalysis =
    Result<(Box<[InstructionSubsiteFacts]>, Vec<UnresolvedOutcomeProof>), AnalysisError>;

struct CompletedStructuralAnalysis {
    states: Vec<Option<PropagatedState>>,
    edges_by_source: Vec<Vec<ControlFlowEdge>>,
    traversal_order: Vec<usize>,
}

const COLLECTOR_SAFETY_WORDS: usize = 16;
const COLLECTOR_SAFETY_X_LIMIT: u16 = 1023;
const COLLECTOR_SAFETY_Y_LIMIT: u16 = 1024;
const COLLECTOR_SAFETY_MAX_WORK: usize = 100_000_000;
const COLLECTOR_SAFETY_MAX_BYTES: usize = 256 * 1024 * 1024;

/// One exact match-context fact that may cross a collector statepoint.
///
/// The current slice does not yet establish a concrete context type from a
/// BEAM validator proof. Retaining the fact in the common transfer state keeps
/// that later authority in one forward analysis rather than adding a parallel
/// type pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MatchContextFact {
    register: Register,
    tail_unit: NonZeroU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ExceptionMarker {
    Never,
    Always,
    Maybe,
}

/// Facts known at a reachable instruction before it runs.
///
/// A set bit denotes a collector-safe word, either an initialized term or a
/// known invalid sentinel. X(1023) is deliberately absent: OTP reserves it as
/// loader scratch, while this state tracks only semantic X(0)..X(1022).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CollectorSafetyKnown {
    x_safe: [u64; COLLECTOR_SAFETY_WORDS],
    y_safe: [u64; COLLECTOR_SAFETY_WORDS],
    exceptional_y_safe: [u64; COLLECTOR_SAFETY_WORDS],
    exception_marker: ExceptionMarker,
    match_context: Option<MatchContextFact>,
}

impl CollectorSafetyKnown {
    fn entry(arity: u32) -> Self {
        let mut state = Self {
            x_safe: [0; COLLECTOR_SAFETY_WORDS],
            y_safe: [0; COLLECTOR_SAFETY_WORDS],
            exceptional_y_safe: [0; COLLECTOR_SAFETY_WORDS],
            exception_marker: ExceptionMarker::Never,
            match_context: None,
        };
        for x in 0..arity.min(u32::from(COLLECTOR_SAFETY_X_LIMIT)) {
            state.set_x_safe(u16::try_from(x).expect("bounded X register"), true);
        }
        state
    }

    fn register_safe(&self, register: Register) -> Option<bool> {
        match register {
            Register::X(index) if index < COLLECTOR_SAFETY_X_LIMIT => {
                Some(bit(&self.x_safe, usize::from(index)))
            }
            Register::Y(index) if index < COLLECTOR_SAFETY_Y_LIMIT => {
                Some(bit(&self.y_safe, usize::from(index)))
            }
            Register::Y(_) => None,
            Register::X(_) => None,
        }
    }

    fn set_register_safe(&mut self, register: Register, safe: bool) -> bool {
        match register {
            Register::X(index) if index < COLLECTOR_SAFETY_X_LIMIT => {
                set_bit(&mut self.x_safe, usize::from(index), safe);
                true
            }
            Register::Y(index) if index < COLLECTOR_SAFETY_Y_LIMIT => {
                set_bit(&mut self.y_safe, usize::from(index), safe);
                true
            }
            Register::Y(_) => false,
            Register::X(_) => false,
        }
    }

    fn set_x_safe(&mut self, index: u16, safe: bool) {
        debug_assert!(index < COLLECTOR_SAFETY_X_LIMIT);
        set_bit(&mut self.x_safe, usize::from(index), safe);
    }

    fn all_exceptional_y_safe(&self, slots: u16) -> bool {
        !matches!(self.exception_marker, ExceptionMarker::Never)
            && (0..slots).all(|index| bit(&self.exceptional_y_safe, usize::from(index)))
    }

    fn clear_x_from(&mut self, first: u32) {
        let first = usize::try_from(first).unwrap_or(usize::MAX);
        for index in first..usize::from(COLLECTOR_SAFETY_X_LIMIT) {
            set_bit(&mut self.x_safe, index, false);
        }
        if self.match_context.is_some_and(
            |context| matches!(context.register, Register::X(index) if usize::from(index) >= first),
        ) {
            self.match_context = None;
        }
        if first == 0 {
            self.exception_marker = ExceptionMarker::Never;
            self.exceptional_y_safe = [0; COLLECTOR_SAFETY_WORDS];
        }
    }

    fn apply_frame_transfer(&mut self, frame: &FrameTransfer) -> bool {
        match frame {
            FrameTransfer::Preserve => true,
            FrameTransfer::Open { slots } | FrameTransfer::Close { slots } => {
                if *slots > COLLECTOR_SAFETY_Y_LIMIT {
                    return false;
                }
                self.y_safe = [0; COLLECTOR_SAFETY_WORDS];
                self.exceptional_y_safe = [0; COLLECTOR_SAFETY_WORDS];
                if matches!(
                    self.match_context,
                    Some(MatchContextFact {
                        register: Register::Y(_),
                        ..
                    })
                ) {
                    self.match_context = None;
                }
                true
            }
            FrameTransfer::Trim { words, remaining } => {
                if words
                    .checked_add(*remaining)
                    .is_none_or(|slots| slots > COLLECTOR_SAFETY_Y_LIMIT)
                {
                    return false;
                }
                self.y_safe = shift_bits_down(self.y_safe, *words);
                self.exceptional_y_safe = shift_bits_down(self.exceptional_y_safe, *words);
                if let Some(context) = self.match_context {
                    self.match_context = match context.register {
                        Register::Y(index) if index >= *words => Some(MatchContextFact {
                            register: Register::Y(index - *words),
                            tail_unit: context.tail_unit,
                        }),
                        Register::Y(_) => None,
                        Register::X(_) => Some(context),
                    };
                }
                true
            }
            FrameTransfer::Restore(restore) => {
                if restore.source_slots() > COLLECTOR_SAFETY_Y_LIMIT
                    || restore.restored_slots() > COLLECTOR_SAFETY_Y_LIMIT
                {
                    return false;
                }
                self.y_safe = shift_bits_up(self.y_safe, restore.trimmed_slots());
                self.exceptional_y_safe =
                    shift_bits_up(self.exceptional_y_safe, restore.trimmed_slots());
                if let Some(context) = self.match_context {
                    self.match_context = match context.register {
                        Register::Y(index) => index
                            .checked_add(restore.trimmed_slots())
                            .filter(|index| *index < COLLECTOR_SAFETY_Y_LIMIT)
                            .map(|index| MatchContextFact {
                                register: Register::Y(index),
                                tail_unit: context.tail_unit,
                            }),
                        Register::X(_) => Some(context),
                    };
                }
                true
            }
            FrameTransfer::ProofDependent { .. } => false,
        }
    }

    fn merge(self, incoming: Self) -> Self {
        let (exception_marker, exceptional_y_safe) = merge_exception_state(self, incoming);
        Self {
            x_safe: and_bits(self.x_safe, incoming.x_safe),
            y_safe: and_bits(self.y_safe, incoming.y_safe),
            exceptional_y_safe,
            exception_marker,
            match_context: (self.match_context == incoming.match_context)
                .then_some(self.match_context)
                .flatten(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// The deliberately inline state gives the per-function workspace one explicit
// bounded allocation. Boxing would turn each dataflow update into a fallible
// allocation and make the peak-memory contract dependent on allocator shape.
#[allow(clippy::large_enum_variant)]
enum RawCollectorSafetyState {
    Unreachable,
    ProofUnavailable,
    Known(CollectorSafetyKnown),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollectorSafetyState {
    Unreachable,
    ProofUnavailable,
    Known(u32),
}

struct CollectorSafetyAnalysis {
    states: Vec<CollectorSafetyState>,
    known: Vec<CollectorSafetyKnown>,
}

/// Tracks actual retained capacities across every simultaneously-live buffer.
///
/// Allocator rounding occurs inside `try_reserve_exact`, so the caller first
/// rejects an impossible requested capacity and then records the actual
/// retained capacity immediately after that fallible allocation. The 256 MiB
/// limit therefore bounds analysis admission and retained workspace, not an
/// allocator's transient internal over-allocation while servicing a request.
#[derive(Debug, Clone, Copy)]
struct CollectorSafetyWorkspace {
    limit: usize,
    retained: usize,
    peak: usize,
}

impl CollectorSafetyWorkspace {
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            retained: 0,
            peak: 0,
        }
    }

    fn replace(&mut self, previous: usize, next: usize) -> Result<(), AnalysisError> {
        let retained = self
            .retained
            .checked_sub(previous)
            .and_then(|retained| retained.checked_add(next))
            .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
        if retained > self.limit {
            return Err(AnalysisError::CollectorSafetyResourceLimit);
        }
        self.retained = retained;
        self.peak = self.peak.max(retained);
        Ok(())
    }

    fn preflight_replace(&self, previous: usize, next: usize) -> Result<(), AnalysisError> {
        self.retained
            .checked_sub(previous)
            .and_then(|retained| retained.checked_add(next))
            .filter(|retained| *retained <= self.limit)
            .map(|_| ())
            .ok_or(AnalysisError::CollectorSafetyResourceLimit)
    }
}

fn collector_safety_capacity_bytes<T>(capacity: usize) -> Result<usize, AnalysisError> {
    capacity
        .checked_mul(size_of::<T>())
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)
}

fn reserve_collector_safety_vec<T>(
    values: &mut Vec<T>,
    additional: usize,
    workspace: &mut CollectorSafetyWorkspace,
) -> Result<(), AnalysisError> {
    let previous = collector_safety_capacity_bytes::<T>(values.capacity())?;
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.preflight_replace(previous, collector_safety_capacity_bytes::<T>(required)?)?;
    values
        .try_reserve_exact(additional)
        .map_err(|_| AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.replace(
        previous,
        collector_safety_capacity_bytes::<T>(values.capacity())?,
    )
}

fn reserve_collector_safety_deque<T>(
    values: &mut VecDeque<T>,
    additional: usize,
    workspace: &mut CollectorSafetyWorkspace,
) -> Result<(), AnalysisError> {
    let previous = collector_safety_capacity_bytes::<T>(values.capacity())?;
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.preflight_replace(previous, collector_safety_capacity_bytes::<T>(required)?)?;
    values
        .try_reserve_exact(additional)
        .map_err(|_| AnalysisError::CollectorSafetyResourceLimit)?;
    workspace.replace(
        previous,
        collector_safety_capacity_bytes::<T>(values.capacity())?,
    )
}

impl CollectorSafetyAnalysis {
    fn state_at(&self, local: usize) -> CollectorSafetyState {
        self.states
            .get(local)
            .copied()
            .unwrap_or(CollectorSafetyState::Unreachable)
    }

    fn known_at(&self, local: usize) -> Option<&CollectorSafetyKnown> {
        let CollectorSafetyState::Known(index) = self.state_at(local) else {
            return None;
        };
        self.known.get(usize::try_from(index).ok()?)
    }
}

fn bit(words: &[u64; COLLECTOR_SAFETY_WORDS], index: usize) -> bool {
    words
        .get(index / u64::BITS as usize)
        .is_some_and(|word| word & (1_u64 << (index % u64::BITS as usize)) != 0)
}

fn set_bit(words: &mut [u64; COLLECTOR_SAFETY_WORDS], index: usize, set: bool) {
    let Some(word) = words.get_mut(index / u64::BITS as usize) else {
        return;
    };
    let mask = 1_u64 << (index % u64::BITS as usize);
    if set {
        *word |= mask;
    } else {
        *word &= !mask;
    }
}

fn and_bits(
    left: [u64; COLLECTOR_SAFETY_WORDS],
    right: [u64; COLLECTOR_SAFETY_WORDS],
) -> [u64; COLLECTOR_SAFETY_WORDS] {
    std::array::from_fn(|index| left[index] & right[index])
}

fn shift_bits_down(
    words: [u64; COLLECTOR_SAFETY_WORDS],
    amount: u16,
) -> [u64; COLLECTOR_SAFETY_WORDS] {
    let amount = usize::from(amount);
    std::array::from_fn(|target| {
        let source_bit = target * u64::BITS as usize + amount;
        let source_word = source_bit / u64::BITS as usize;
        let shift = source_bit % u64::BITS as usize;
        let lower = words.get(source_word).copied().unwrap_or(0) >> shift;
        if shift == 0 {
            lower
        } else {
            lower
                | (words.get(source_word + 1).copied().unwrap_or(0) << (u64::BITS as usize - shift))
        }
    })
}

fn shift_bits_up(
    words: [u64; COLLECTOR_SAFETY_WORDS],
    amount: u16,
) -> [u64; COLLECTOR_SAFETY_WORDS] {
    let amount = usize::from(amount);
    std::array::from_fn(|target| {
        let source_bit = target * u64::BITS as usize;
        let source_word = source_bit / u64::BITS as usize;
        let shift = amount % u64::BITS as usize;
        let whole_words = amount / u64::BITS as usize;
        let source = source_word.checked_sub(whole_words);
        let lower = source
            .and_then(|index| words.get(index))
            .copied()
            .unwrap_or(0)
            << shift;
        if shift == 0 {
            lower
        } else {
            lower
                | (source
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| words.get(index))
                    .copied()
                    .unwrap_or(0)
                    >> (u64::BITS as usize - shift))
        }
    })
}

fn merge_exception_state(
    left: CollectorSafetyKnown,
    right: CollectorSafetyKnown,
) -> (ExceptionMarker, [u64; COLLECTOR_SAFETY_WORDS]) {
    let left_has_exception = !matches!(left.exception_marker, ExceptionMarker::Never);
    let right_has_exception = !matches!(right.exception_marker, ExceptionMarker::Never);
    let has_normal = !matches!(left.exception_marker, ExceptionMarker::Always)
        || !matches!(right.exception_marker, ExceptionMarker::Always);
    let marker = match (left_has_exception || right_has_exception, has_normal) {
        (false, _) => ExceptionMarker::Never,
        (true, false) => ExceptionMarker::Always,
        (true, true) => ExceptionMarker::Maybe,
    };
    let exceptional_y_safe = match (left_has_exception, right_has_exception) {
        (true, true) => and_bits(left.exceptional_y_safe, right.exceptional_y_safe),
        (true, false) => left.exceptional_y_safe,
        (false, true) => right.exceptional_y_safe,
        (false, false) => [0; COLLECTOR_SAFETY_WORDS],
    };
    (marker, exceptional_y_safe)
}

fn collector_safety_cmp(left: &CollectorSafetyKnown, right: &CollectorSafetyKnown) -> Ordering {
    left.x_safe
        .cmp(&right.x_safe)
        .then_with(|| left.y_safe.cmp(&right.y_safe))
        .then_with(|| left.exceptional_y_safe.cmp(&right.exceptional_y_safe))
        .then_with(|| {
            exception_marker_key(left.exception_marker)
                .cmp(&exception_marker_key(right.exception_marker))
        })
        .then_with(|| {
            match_context_key(left.match_context).cmp(&match_context_key(right.match_context))
        })
}

const fn exception_marker_key(marker: ExceptionMarker) -> u8 {
    match marker {
        ExceptionMarker::Never => 0,
        ExceptionMarker::Always => 1,
        ExceptionMarker::Maybe => 2,
    }
}

fn match_context_key(context: Option<MatchContextFact>) -> (u8, u16, u32) {
    match context {
        None => (0, 0, 0),
        Some(MatchContextFact {
            register: Register::X(index),
            tail_unit,
        }) => (1, index, tail_unit.get()),
        Some(MatchContextFact {
            register: Register::Y(index),
            tail_unit,
        }) => (2, index, tail_unit.get()),
    }
}

fn analyze_collector_safety(
    module: &DreamModule,
    range: &Range<usize>,
    function: &FunctionIr,
    structural: &CompletedStructuralAnalysis,
) -> Result<CollectorSafetyAnalysis, AnalysisError> {
    let length = range.len();
    let mut workspace = CollectorSafetyWorkspace::new(COLLECTOR_SAFETY_MAX_BYTES);

    let mut states = Vec::new();
    reserve_collector_safety_vec(&mut states, length, &mut workspace)?;
    states.resize(length, RawCollectorSafetyState::Unreachable);
    let mut queued = Vec::new();
    reserve_collector_safety_vec(&mut queued, length, &mut workspace)?;
    queued.resize(length, false);
    let mut queue = VecDeque::new();
    reserve_collector_safety_deque(&mut queue, length, &mut workspace)?;
    let Some(entry) = states.first_mut() else {
        return Err(AnalysisError::MissingFunctionRange {
            entry: function.entry,
        });
    };
    *entry = collector_safety_entry_state(function.arity);
    queue.push_back(0);
    queued[0] = true;

    let mut work = 0_usize;
    while let Some(local) = queue.pop_front() {
        queued[local] = false;
        let state = states[local];
        if matches!(state, RawCollectorSafetyState::Unreachable) {
            continue;
        }
        let offset = range.start + local;
        for edge in structural
            .edges_by_source
            .get(local)
            .ok_or(AnalysisError::IndexOverflow)?
        {
            consume_collector_safety_work(&mut work, COLLECTOR_SAFETY_MAX_WORK)?;
            let Some(target) = edge.target else {
                continue;
            };
            let target_local = target
                .index()
                .checked_sub(range.start)
                .filter(|target| *target < length)
                .ok_or(AnalysisError::IndexOverflow)?;
            let incoming = match state {
                RawCollectorSafetyState::Known(state) => {
                    transfer_collector_safety(&module.instructions[offset], state, edge)
                }
                RawCollectorSafetyState::ProofUnavailable => {
                    RawCollectorSafetyState::ProofUnavailable
                }
                RawCollectorSafetyState::Unreachable => {
                    unreachable!("unreachable states do not queue")
                }
            };
            let merged = merge_collector_safety_state(states[target_local], incoming);
            if merged == states[target_local] {
                continue;
            }
            states[target_local] = merged;
            if !queued[target_local] {
                queue.push_back(target_local);
                queued[target_local] = true;
            }
        }
    }

    // Final state values are interned only after the fixed point. This keeps
    // the transfer loop simple while ensuring every consumer sees canonical
    // proof values rather than one copy per instruction.
    let mut known_locals = Vec::new();
    reserve_collector_safety_vec(&mut known_locals, length, &mut workspace)?;
    for (local, state) in states.iter().enumerate() {
        if matches!(state, RawCollectorSafetyState::Known(_)) {
            known_locals.push(local);
        }
    }
    known_locals.sort_unstable_by(|left, right| {
        let (RawCollectorSafetyState::Known(left), RawCollectorSafetyState::Known(right)) =
            (states[*left], states[*right])
        else {
            unreachable!("known locals retain only known collector states");
        };
        collector_safety_cmp(&left, &right)
    });
    let mut known = Vec::new();
    reserve_collector_safety_vec(&mut known, known_locals.len(), &mut workspace)?;
    for &local in &known_locals {
        let RawCollectorSafetyState::Known(value) = states[local] else {
            unreachable!("known local state changed after the fixed point");
        };
        if known.last().copied() != Some(value) {
            known.push(value);
        }
    }
    let mut canonical = Vec::new();
    reserve_collector_safety_vec(&mut canonical, length, &mut workspace)?;
    for state in states.iter().copied() {
        let state = match state {
            RawCollectorSafetyState::Unreachable => CollectorSafetyState::Unreachable,
            RawCollectorSafetyState::ProofUnavailable => CollectorSafetyState::ProofUnavailable,
            RawCollectorSafetyState::Known(value) => {
                let index = known
                    .binary_search_by(|candidate| collector_safety_cmp(candidate, &value))
                    .map_err(|_| AnalysisError::IndexOverflow)?;
                CollectorSafetyState::Known(
                    u32::try_from(index)
                        .map_err(|_| AnalysisError::CollectorSafetyResourceLimit)?,
                )
            }
        };
        canonical.push(state);
    }

    let queue_bytes = collector_safety_capacity_bytes::<usize>(queue.capacity())?;
    workspace.replace(queue_bytes, 0)?;
    drop(queue);
    let queued_bytes = collector_safety_capacity_bytes::<bool>(queued.capacity())?;
    workspace.replace(queued_bytes, 0)?;
    drop(queued);
    let known_locals_bytes = collector_safety_capacity_bytes::<usize>(known_locals.capacity())?;
    workspace.replace(known_locals_bytes, 0)?;
    drop(known_locals);
    let states_bytes =
        collector_safety_capacity_bytes::<RawCollectorSafetyState>(states.capacity())?;
    workspace.replace(states_bytes, 0)?;
    drop(states);

    Ok(CollectorSafetyAnalysis {
        states: canonical,
        known,
    })
}

fn collector_safety_entry_state(arity: u32) -> RawCollectorSafetyState {
    if arity > u32::from(COLLECTOR_SAFETY_X_LIMIT) {
        RawCollectorSafetyState::ProofUnavailable
    } else {
        RawCollectorSafetyState::Known(CollectorSafetyKnown::entry(arity))
    }
}

fn consume_collector_safety_work(work: &mut usize, limit: usize) -> Result<(), AnalysisError> {
    *work = work
        .checked_add(1)
        .filter(|work| *work <= limit)
        .ok_or(AnalysisError::CollectorSafetyResourceLimit)?;
    Ok(())
}

fn merge_collector_safety_state(
    existing: RawCollectorSafetyState,
    incoming: RawCollectorSafetyState,
) -> RawCollectorSafetyState {
    match (existing, incoming) {
        (RawCollectorSafetyState::Unreachable, incoming) => incoming,
        (existing, RawCollectorSafetyState::Unreachable) => existing,
        (RawCollectorSafetyState::ProofUnavailable, _)
        | (_, RawCollectorSafetyState::ProofUnavailable) => {
            RawCollectorSafetyState::ProofUnavailable
        }
        (RawCollectorSafetyState::Known(existing), RawCollectorSafetyState::Known(incoming)) => {
            RawCollectorSafetyState::Known(existing.merge(incoming))
        }
    }
}

fn transfer_collector_safety(
    instruction: &Instruction,
    state: CollectorSafetyKnown,
    edge: &ControlFlowEdge,
) -> RawCollectorSafetyState {
    if instruction_uses_out_of_range_register(instruction) {
        return RawCollectorSafetyState::ProofUnavailable;
    }
    let mut next = state;
    if let XRegisterClobber::From(first) = edge.transfer.x_clobber {
        next.clear_x_from(first);
    }
    if !next.apply_frame_transfer(&edge.transfer.frame) {
        return RawCollectorSafetyState::ProofUnavailable;
    }

    match instruction {
        Instruction::Allocate { .. } | Instruction::AllocateHeap { .. } => {}
        Instruction::InitYregs { regs } => {
            for register in regs {
                set_collector_register_safe(&mut next, Register::Y(*register), true);
                overwrite_match_context(&mut next, Register::Y(*register));
            }
        }
        Instruction::Move { src, dst } => {
            let safe = operand_collector_safe(state, src);
            let Some(safe) = safe else {
                return RawCollectorSafetyState::ProofUnavailable;
            };
            if !set_collector_register_safe(&mut next, *dst, safe) {
                return RawCollectorSafetyState::ProofUnavailable;
            }
            move_match_context(&mut next, state, src, *dst);
            if matches!(dst, Register::X(0)) && !matches!(src, Operand::Register(Register::X(0))) {
                clear_exception_marker(&mut next);
            }
        }
        Instruction::Swap { a, b } => {
            let (Some(a_safe), Some(b_safe)) = (state.register_safe(*a), state.register_safe(*b))
            else {
                return RawCollectorSafetyState::ProofUnavailable;
            };
            if !set_collector_register_safe(&mut next, *a, b_safe)
                || !set_collector_register_safe(&mut next, *b, a_safe)
            {
                return RawCollectorSafetyState::ProofUnavailable;
            }
            swap_match_context(&mut next, state, *a, *b);
            if matches!(a, Register::X(0)) || matches!(b, Register::X(0)) {
                clear_exception_marker(&mut next);
            }
        }
        _ => {
            for register in &edge.transfer.term_definitions {
                if !set_collector_register_safe(&mut next, *register, true) {
                    return RawCollectorSafetyState::ProofUnavailable;
                }
                overwrite_match_context(&mut next, *register);
                if matches!(register, Register::X(0)) {
                    clear_exception_marker(&mut next);
                }
            }
        }
    }

    if matches!(edge.kind, ControlFlowEdgeKind::ExceptionToHandler { .. }) {
        next.set_x_safe(0, true);
        for index in 1..=3 {
            next.set_x_safe(index, true);
        }
        next.exception_marker = ExceptionMarker::Always;
        next.exceptional_y_safe = next.y_safe;
        next.match_context = None;
    }
    RawCollectorSafetyState::Known(next)
}

fn instruction_uses_out_of_range_register(instruction: &Instruction) -> bool {
    let mut unsupported = false;
    instruction.visit_term_register_uses(&mut |register| {
        unsupported |= !collector_safety_register_is_semantic(register);
    });
    instruction.visit_term_register_defs(&mut |register| {
        unsupported |= !collector_safety_register_is_semantic(register);
    });
    unsupported
}

const fn collector_safety_register_is_semantic(register: Register) -> bool {
    match register {
        Register::X(index) => index < COLLECTOR_SAFETY_X_LIMIT,
        Register::Y(index) => index < COLLECTOR_SAFETY_Y_LIMIT,
    }
}

fn operand_collector_safe(state: CollectorSafetyKnown, operand: &Operand) -> Option<bool> {
    match operand {
        Operand::Literal(_) => Some(true),
        Operand::Register(register) => state.register_safe(*register),
    }
}

fn set_collector_register_safe(
    state: &mut CollectorSafetyKnown,
    register: Register,
    safe: bool,
) -> bool {
    if !state.set_register_safe(register, safe) {
        return false;
    }
    if let Register::Y(index) = register {
        set_bit(&mut state.exceptional_y_safe, usize::from(index), safe);
    }
    true
}

fn clear_exception_marker(state: &mut CollectorSafetyKnown) {
    state.exception_marker = ExceptionMarker::Never;
    state.exceptional_y_safe = [0; COLLECTOR_SAFETY_WORDS];
}

fn overwrite_match_context(state: &mut CollectorSafetyKnown, register: Register) {
    if state
        .match_context
        .is_some_and(|context| context.register == register)
    {
        state.match_context = None;
    }
}

fn move_match_context(
    target: &mut CollectorSafetyKnown,
    source: CollectorSafetyKnown,
    operand: &Operand,
    destination: Register,
) {
    overwrite_match_context(target, destination);
    if matches!(operand, Operand::Register(register) if source.match_context.is_some_and(|context| context.register == *register))
    {
        let context = source.match_context.expect("matched context exists");
        target.match_context = Some(MatchContextFact {
            register: destination,
            tail_unit: context.tail_unit,
        });
    }
}

fn swap_match_context(
    target: &mut CollectorSafetyKnown,
    source: CollectorSafetyKnown,
    left: Register,
    right: Register,
) {
    let Some(context) = source.match_context else {
        return;
    };
    target.match_context = match context.register {
        register if register == left => Some(MatchContextFact {
            register: right,
            tail_unit: context.tail_unit,
        }),
        register if register == right => Some(MatchContextFact {
            register: left,
            tail_unit: context.tail_unit,
        }),
        _ => Some(context),
    };
}

impl DreamModule {
    /// Analyze one function into an owned, outcome-specific semantic CFG.
    ///
    /// Only instructions reachable from the function entry are structurally
    /// validated. This is required for lowered tail-call fusion, which keeps
    /// length-preserving dead residual instructions after the fused transfer.
    ///
    /// # Errors
    ///
    /// Returns [`AnalysisError`] when the function has no canonical range or
    /// any reachable control-flow path violates BEAM frame, handler, register,
    /// target, or join invariants.
    pub fn analyze_function(&self, function: &FunctionIr) -> Result<FunctionFacts, AnalysisError> {
        self.analyze_function_with_internal_subsite_analyzer(function, internal_subsite_facts)
    }

    fn analyze_function_with_internal_subsite_analyzer<F>(
        &self,
        function: &FunctionIr,
        mut analyze_internal_subsites: F,
    ) -> Result<FunctionFacts, AnalysisError>
    where
        F: FnMut(
            &DreamModule,
            &Range<usize>,
            usize,
            &StructuralState,
            FunctionSourceIdentity,
            &CompletedStructuralAnalysis,
            Option<&CollectorSafetyAnalysis>,
        ) -> InternalSubsiteAnalysis,
    {
        let range = self.function_instruction_range(function).ok_or(
            AnalysisError::MissingFunctionRange {
                entry: function.entry,
            },
        )?;
        let function_mfa = Mfa::new(
            self.own_atom(self.name).clone(),
            self.own_atom(function.name).clone(),
            function.arity,
        );
        let source = FunctionSourceIdentity {
            module: self.semantic_identity(),
            entry: function.entry,
        };
        let mut instructions = Vec::with_capacity(range.len());
        for offset in range.clone() {
            let mut term_uses = Vec::new();
            self.instructions[offset]
                .visit_term_register_uses(&mut |register| term_uses.push(register));
            let mut term_definitions = Vec::new();
            self.instructions[offset]
                .visit_term_register_defs(&mut |register| term_definitions.push(register));
            let mut float_uses = Vec::new();
            self.instructions[offset]
                .visit_float_register_uses(&mut |register| float_uses.push(register));
            let mut float_definitions = Vec::new();
            self.instructions[offset]
                .visit_float_register_defs(&mut |register| float_definitions.push(register));
            let mut effects = Vec::new();
            self.instructions[offset]
                .visit_semantic_effects(self, &mut |effect| effects.push(effect));
            let mut liveness_inputs = Vec::new();
            self.instructions[offset]
                .visit_liveness_inputs(&mut |input| liveness_inputs.push(input));
            instructions.push(InstructionFacts {
                source: InstructionSource {
                    function: source,
                    offset: InstructionOffset::new(offset),
                },
                reachability: InstructionReachability::Unreachable,
                term_uses: term_uses.into_boxed_slice(),
                term_definitions: term_definitions.into_boxed_slice(),
                float_uses: float_uses.into_boxed_slice(),
                float_definitions: float_definitions.into_boxed_slice(),
                effects: effects.into_boxed_slice(),
                liveness_inputs: liveness_inputs.into_boxed_slice(),
                internal_subsites: Box::new([]),
            });
        }

        let mut states = vec![None; range.len()];
        let mut edges_by_source: Vec<Vec<ControlFlowEdge>> =
            (0..range.len()).map(|_| Vec::new()).collect();
        let mut queue = VecDeque::new();
        let Some(entry_state) = states.first_mut() else {
            return Err(AnalysisError::MissingFunctionRange {
                entry: function.entry,
            });
        };
        *entry_state = Some(PropagatedState::Complete(StructuralState::entry()));
        queue.push_back(0usize);
        let mut traversal_order = Vec::with_capacity(range.len());

        while let Some(local) = queue.pop_front() {
            traversal_order.push(local);
            let offset = range.start + local;
            let state = states
                .get(local)
                .and_then(Option::as_ref)
                .cloned()
                .ok_or(AnalysisError::IndexOverflow)?;
            let outcomes = match &state {
                PropagatedState::Complete(state) => {
                    instructions[local].reachability =
                        InstructionReachability::Reachable(state.public()?);
                    analyze_instruction(self, &range, offset, state, &function_mfa)?
                }
                PropagatedState::ProofDependent(proof) => {
                    instructions[local].reachability = InstructionReachability::ProofDependent {
                        proof: proof.clone(),
                    };
                    analyze_proof_dependent_instruction(self, offset, proof, &function_mfa)?
                }
            };
            if outcomes.iter().any(|outcome| {
                matches!(
                    outcome.edge.kind,
                    ControlFlowEdgeKind::ExceptionToHandler { .. }
                        | ControlFlowEdgeKind::ExceptionEscape
                )
            }) && !instructions[local]
                .effects
                .iter()
                .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(_)))
            {
                let mut effects = instructions[local].effects.to_vec();
                effects.push(whole_instruction_effect(SemanticEffectKind::Raise(
                    RaiseEffect::May,
                )));
                instructions[local].effects = effects.into_boxed_slice();
            }
            for outcome in outcomes {
                if let (Some(target), Some(target_state)) =
                    (outcome.edge.target, outcome.target_state)
                {
                    let target_local = target
                        .index()
                        .checked_sub(range.start)
                        .filter(|target| *target < range.len())
                        .ok_or(AnalysisError::IncompatibleJoin { target })?;
                    match &states[target_local] {
                        None => {
                            states[target_local] = Some(target_state);
                            queue.push_back(target_local);
                        }
                        Some(existing) if *existing == target_state => {}
                        Some(_) => {
                            return Err(AnalysisError::IncompatibleJoin { target });
                        }
                    }
                }
                edges_by_source[local].push(outcome.edge);
            }
        }

        let structural = CompletedStructuralAnalysis {
            states,
            edges_by_source,
            traversal_order,
        };
        let collector_safety = collector_safety_is_needed(self, &range, &structural)
            .then(|| analyze_collector_safety(self, &range, function, &structural))
            .transpose()?;
        let mut unresolved_outcomes = Vec::new();
        for &local in &structural.traversal_order {
            let state = structural
                .states
                .get(local)
                .and_then(Option::as_ref)
                .ok_or(AnalysisError::IndexOverflow)?;
            let PropagatedState::Complete(state) = state else {
                continue;
            };
            let offset = range.start + local;
            let (internal_subsites, unresolved) = analyze_internal_subsites(
                self,
                &range,
                offset,
                state,
                source,
                &structural,
                collector_safety.as_ref(),
            )?;
            instructions[local].internal_subsites = internal_subsites;
            for proof in unresolved {
                if !unresolved_outcomes.contains(&proof) {
                    unresolved_outcomes.push(proof);
                }
            }
        }

        let CompletedStructuralAnalysis {
            states,
            edges_by_source,
            traversal_order: _,
        } = structural;

        let edges = edges_by_source
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .into_boxed_slice();
        for state in states.into_iter().flatten() {
            let PropagatedState::ProofDependent(proof) = state else {
                continue;
            };
            if !unresolved_outcomes.contains(&proof) {
                unresolved_outcomes.push(proof);
            }
        }
        Ok(FunctionFacts {
            source,
            function: function_mfa,
            range: InstructionOffset::new(range.start)..InstructionOffset::new(range.end),
            instructions: instructions.into_boxed_slice(),
            edges,
            unresolved_outcomes: unresolved_outcomes.into_boxed_slice(),
        })
    }

    /// Analyze every function in definition order.
    ///
    /// # Errors
    ///
    /// Returns the first [`AnalysisError`] encountered in definition order.
    pub fn analyze_functions(&self) -> Result<Vec<FunctionFacts>, AnalysisError> {
        self.functions
            .iter()
            .map(|function| self.analyze_function(function))
            .collect()
    }
}

fn collector_safety_is_needed(
    module: &DreamModule,
    range: &Range<usize>,
    structural: &CompletedStructuralAnalysis,
) -> bool {
    structural.traversal_order.iter().any(|local| {
        matches!(
            module.instructions[range.start + local],
            Instruction::CatchEnd { .. }
        )
    })
}

fn internal_subsite_facts(
    module: &DreamModule,
    range: &Range<usize>,
    offset: usize,
    state: &StructuralState,
    function: FunctionSourceIdentity,
    structural: &CompletedStructuralAnalysis,
    collector_safety: Option<&CollectorSafetyAnalysis>,
) -> InternalSubsiteAnalysis {
    let instruction_offset = InstructionOffset::new(offset);

    match &module.instructions[offset] {
        Instruction::BsMatch { commands, .. } => {
            let mut unresolved = Vec::new();
            // OTP enters validate_bs_match/5 with Ensured=0. This is an
            // abstract validator budget, not the runtime field width.
            let mut remaining = BsMatchRemainingProof::Ensured(0);
            let mut poisoned_by = None;
            for (command_index, command) in commands.iter().enumerate() {
                let index =
                    u32::try_from(command_index).map_err(|_| AnalysisError::IndexOverflow)?;
                if matches!(command, BsMatchCommand::NeverMatches) {
                    break;
                }
                let before = remaining;
                if let Some(command) = poisoned_by {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: BsMatchRemainingProof::Unproven,
                        gap: BsMatchProofGap::PriorCommandUnresolved { command },
                    });
                    continue;
                }
                let mut gap = None;

                match command {
                    BsMatchCommand::NeverMatches => break,
                    BsMatchCommand::EnsureAtLeast { size, unit } => {
                        if *unit == 0 {
                            gap = Some(BsMatchProofGap::InvalidEnsureUnit { unit: *unit });
                        } else {
                            // The command validator accepts every positive
                            // context unit here. Source field-unit limits are
                            // a separate compiler/loader obligation.
                            remaining = BsMatchRemainingProof::Ensured(*size);
                        }
                    }
                    BsMatchCommand::EnsureExactly { stride } => {
                        remaining = BsMatchRemainingProof::Ensured(*stride);
                    }
                    BsMatchCommand::Eq { bits, .. } => {
                        if *bits > 64 {
                            gap = Some(BsMatchProofGap::InvalidEqWidth { bits: *bits });
                        } else if let Some(after) = remaining.consume(*bits) {
                            remaining = after;
                        } else {
                            gap =
                                Some(BsMatchProofGap::InsufficientEnsuredBits { required: *bits });
                        }
                    }
                    BsMatchCommand::Skip { stride } => {
                        if let Some(after) = remaining.consume(*stride) {
                            remaining = after;
                        } else {
                            gap = Some(BsMatchProofGap::InsufficientEnsuredBits {
                                required: *stride,
                            });
                        }
                    }
                    BsMatchCommand::Integer { size, .. }
                    | BsMatchCommand::Binary {
                        size: Some(size), ..
                    } => {
                        // OTP 29's `validate_bs_match/5` clause for integer and
                        // binary commands calls `consume_bits(I, Size,
                        // Ensured)`. It subtracts the encoded command Size, not
                        // the source bit-syntax Size * Unit field width. See
                        // lib/compiler/src/beam_validator.erl.
                        if let Some(after) = remaining.consume(*size) {
                            remaining = after;
                        } else {
                            gap =
                                Some(BsMatchProofGap::InsufficientEnsuredBits { required: *size });
                        }
                    }
                    BsMatchCommand::Binary { size: None, .. } => {
                        gap = Some(BsMatchProofGap::VariableBinarySize);
                    }
                    BsMatchCommand::GetTail { .. } => {
                        // OTP ignores the encoded unit, obtains the concrete
                        // unit from the outer context type, and resets the
                        // command budget. The concrete unit is deliberately
                        // not guessed here.
                        remaining = BsMatchRemainingProof::Ensured(0);
                    }
                    BsMatchCommand::Utf8 { .. }
                    | BsMatchCommand::Utf16 { .. }
                    | BsMatchCommand::Utf32 { .. } => {
                        unresolved.push(UnresolvedOutcomeProof::FoldedBsMatchUtfCommand {
                            instruction: instruction_offset,
                            command: index,
                        });
                        remaining = BsMatchRemainingProof::Unproven;
                        poisoned_by = Some(index);
                        continue;
                    }
                }

                if let Some(gap) = gap {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: before,
                        gap,
                    });
                    remaining = BsMatchRemainingProof::Unproven;
                    poisoned_by = Some(index);
                    continue;
                }

                let Some(live) = bs_match_live(command) else {
                    continue;
                };

                let context_gap = match &module.instructions[offset] {
                    Instruction::BsMatch {
                        ctx: Operand::Literal(_),
                        ..
                    } => InternalSiteProofGap::InvalidMatchContextOperand,
                    Instruction::BsMatch {
                        ctx: Operand::Register(_),
                        ..
                    } => InternalSiteProofGap::MatchContextTypeUnavailable,
                    _ => unreachable!("bs_match arm must retain a bs_match instruction"),
                };
                for gap in [
                    Some(context_gap),
                    matches!(command, BsMatchCommand::GetTail { .. })
                        .then_some(InternalSiteProofGap::MatchContextTailUnitUnavailable),
                    Some(InternalSiteProofGap::WholeFrameYInitializationUnavailable),
                ]
                .into_iter()
                .flatten()
                {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: before,
                        gap: BsMatchProofGap::SitePrerequisite { gap },
                    });
                }
                if let Some(gap) = bs_match_live_gap(&module.instructions[offset], live) {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: before,
                        gap,
                    });
                    if matches!(
                        gap,
                        BsMatchProofGap::ContextOutsideLivePrefix { .. }
                            | BsMatchProofGap::InvalidLiveCount { .. }
                    ) {
                        remaining = BsMatchRemainingProof::Unproven;
                        poisoned_by = Some(index);
                    }
                }
            }
            Ok((Box::new([]), unresolved))
        }
        Instruction::CatchEnd { .. } => {
            let local = offset
                .checked_sub(range.start)
                .ok_or(AnalysisError::IndexOverflow)?;
            let slots = require_open_frame(state.frame, instruction_offset)?.slots;
            let Some(safety) = collector_safety.and_then(|analysis| analysis.known_at(local))
            else {
                return unavailable_catch_end_sites(instruction_offset);
            };
            if matches!(safety.exception_marker, ExceptionMarker::Never) {
                return Ok((Box::new([]), Vec::new()));
            }
            if !safety.all_exceptional_y_safe(slots) {
                return unavailable_catch_end_sites(instruction_offset);
            }
            let edge = structural
                .edges_by_source
                .get(local)
                .and_then(|edges| {
                    edges
                        .iter()
                        .find(|edge| matches!(edge.kind, ControlFlowEdgeKind::FallThrough))
                })
                .ok_or(AnalysisError::IndexOverflow)?;
            let source = InstructionSource {
                function,
                offset: instruction_offset,
            };
            let subsite_facts = [
                catch_end_subsite(
                    source,
                    InstructionSubsite::CatchEndStacktrace,
                    state.public()?,
                    edge,
                ),
                catch_end_subsite(
                    source,
                    InstructionSubsite::CatchEndExitTuple,
                    state.public()?,
                    edge,
                ),
            ];
            Ok((Box::new(subsite_facts), Vec::new()))
        }
        _ => Ok((Box::new([]), Vec::new())),
    }
}

fn unavailable_catch_end_sites(instruction: InstructionOffset) -> InternalSubsiteAnalysis {
    let unresolved = [
        InstructionSubsite::CatchEndStacktrace,
        InstructionSubsite::CatchEndExitTuple,
    ]
    .into_iter()
    .map(
        |subsite| UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
            instruction,
            subsite,
            gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
        },
    )
    .collect();
    Ok((Box::new([]), unresolved))
}

fn catch_end_subsite(
    source: InstructionSource,
    subsite: InstructionSubsite,
    pre_state: InstructionState,
    edge: &ControlFlowEdge,
) -> InstructionSubsiteFacts {
    let target = edge.target.map(|offset| {
        InstructionSite::instruction(InstructionSource {
            function: source.function,
            offset,
        })
    });
    InstructionSubsiteFacts {
        site: InstructionSite::new(source, subsite),
        pre_state,
        actions: Box::from([ExecutionAction {
            source: InstructionSite::new(source, subsite),
            target,
            kind: edge.kind.clone(),
            transfer: edge.transfer.clone(),
        }]),
    }
}

fn bs_match_context_gap(instruction: &Instruction, live: u32) -> Option<BsMatchProofGap> {
    let Instruction::BsMatch { ctx, .. } = instruction else {
        return None;
    };
    match ctx {
        Operand::Register(Register::X(context)) if u32::from(*context) >= live => {
            Some(BsMatchProofGap::ContextOutsideLivePrefix {
                context: *context,
                live,
            })
        }
        Operand::Register(Register::X(_) | Register::Y(_)) | Operand::Literal(_) => None,
    }
}

fn bs_match_live_gap(instruction: &Instruction, live: u32) -> Option<BsMatchProofGap> {
    if let Some(gap) = bs_match_context_gap(instruction, live) {
        return Some(gap);
    }
    if live > 1023 {
        Some(BsMatchProofGap::InvalidLiveCount { live })
    } else if live > 0 {
        // Structural analysis currently tracks frame and handler state,
        // not per-X-register initialization. Function arity and command
        // provenance are not substitutes for OTP verify_live/2.
        Some(BsMatchProofGap::LivePrefixInitializationUnproven { live })
    } else {
        None
    }
}

fn analyze_instruction(
    module: &DreamModule,
    range: &Range<usize>,
    offset: usize,
    state: &StructuralState,
    function: &Mfa,
) -> Result<Vec<Outcome>, AnalysisError> {
    let source = InstructionOffset::new(offset);
    let instruction = &module.instructions[offset];
    validate_term_uses(instruction, state.frame, source)?;
    validate_call_target(module, instruction, source, function)?;
    if let Some(outcome) = atomic_tail_call_dependency(module, range, offset, state, function)? {
        return Ok(vec![outcome]);
    }
    let post_state = structural_transition(module, range, instruction, state, source)?;
    validate_term_definitions(instruction, post_state.frame, source)?;

    match instruction.flow() {
        crate::InstructionFlow::FallThrough => {
            let target = next_offset(range, source)?;
            let mut outcomes = Vec::with_capacity(2);
            let kind = if runtime_completion_edge(instruction) {
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::RuntimeCompletion,
                }
            } else {
                ControlFlowEdgeKind::FallThrough
            };
            outcomes.push(Outcome {
                edge: ControlFlowEdge {
                    source,
                    target: Some(target),
                    kind,
                    transfer: success_transfer(instruction),
                },
                target_state: Some(post_state.into()),
            });
            if instruction_may_raise(module, instruction) {
                outcomes.push(exception_outcome(instruction, source, state)?);
            }
            Ok(outcomes)
        }
        crate::InstructionFlow::Branch => {
            let target = next_offset(range, source)?;
            let success_kind = if runtime_completion_edge(instruction) {
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::RuntimeCompletion,
                }
            } else {
                ControlFlowEdgeKind::FallThrough
            };
            let mut outcomes = vec![Outcome {
                edge: ControlFlowEdge {
                    source,
                    target: Some(target),
                    kind: success_kind,
                    transfer: success_transfer(instruction),
                },
                target_state: Some(post_state.into()),
            }];
            let fail = branch_fail_label(instruction);
            if fail == Label::NO_FAIL {
                outcomes.push(exception_outcome(instruction, source, state)?);
            } else {
                outcomes.push(branch_failure_outcome(
                    module,
                    range,
                    instruction,
                    source,
                    fail,
                    state,
                )?);
            }
            Ok(outcomes)
        }
        crate::InstructionFlow::Jump => analyze_jump(module, range, instruction, source, state),
        crate::InstructionFlow::Call => {
            let target = next_offset(range, source)?;
            let call_target = call_target(module, instruction, function);
            Ok(vec![
                Outcome {
                    edge: ControlFlowEdge {
                        source,
                        target: Some(target),
                        kind: ControlFlowEdgeKind::CallReturn {
                            target: call_target,
                        },
                        transfer: success_transfer(instruction),
                    },
                    target_state: Some(post_state.into()),
                },
                exception_outcome(instruction, source, state)?,
            ])
        }
        crate::InstructionFlow::TailCall => Ok(vec![Outcome {
            edge: ControlFlowEdge {
                source,
                target: None,
                kind: ControlFlowEdgeKind::TailTransfer {
                    target: call_target(module, instruction, function),
                },
                transfer: success_transfer(instruction),
            },
            target_state: None,
        }]),
        crate::InstructionFlow::Return => Ok(vec![Outcome {
            edge: ControlFlowEdge {
                source,
                target: None,
                kind: ControlFlowEdgeKind::Return,
                transfer: success_transfer(instruction),
            },
            target_state: None,
        }]),
        crate::InstructionFlow::Raise => Ok(vec![exception_outcome(instruction, source, state)?]),
        crate::InstructionFlow::Suspend => {
            analyze_suspend(module, range, instruction, source, state)
        }
    }
}

fn atomic_tail_call_dependency(
    module: &DreamModule,
    range: &Range<usize>,
    offset: usize,
    state: &StructuralState,
    function: &Mfa,
) -> Result<Option<Outcome>, AnalysisError> {
    let Some(site) = module.lowering_provenance.atomic_tail_call_at(offset) else {
        return Ok(None);
    };
    let source = InstructionOffset::new(offset);
    let Instruction::Deallocate { n } = &module.instructions[offset] else {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    };
    let tail_call = site.tail_call;
    if tail_call != offset.saturating_add(1) || !range.contains(&tail_call) {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    }
    let tail_instruction = &module.instructions[tail_call];
    if !matches!(
        tail_instruction,
        Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. }
    ) {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    }
    require_no_handlers(state, source)?;
    let frame = require_open_frame(state.frame, source)?;
    if frame.slots == *n {
        return Ok(None);
    }

    let proof = UnresolvedOutcomeProof::AtomicTailCallDeallocation {
        deallocate_instruction: source,
        tail_call_instruction: InstructionOffset::new(tail_call),
        deallocate_slots: *n,
        open_slots: frame.slots,
        target: call_target(module, tail_instruction, function),
    };
    let mut transfer = success_transfer(&module.instructions[offset]);
    transfer.frame = FrameTransfer::ProofDependent {
        proof: proof.clone(),
    };
    Ok(Some(Outcome {
        edge: ControlFlowEdge {
            source,
            target: Some(InstructionOffset::new(tail_call)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer,
        },
        target_state: Some(PropagatedState::ProofDependent(proof)),
    }))
}

fn analyze_proof_dependent_instruction(
    module: &DreamModule,
    offset: usize,
    proof: &UnresolvedOutcomeProof,
    function: &Mfa,
) -> Result<Vec<Outcome>, AnalysisError> {
    let source = InstructionOffset::new(offset);
    let UnresolvedOutcomeProof::AtomicTailCallDeallocation {
        tail_call_instruction,
        target,
        ..
    } = proof
    else {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    };
    let instruction = &module.instructions[offset];
    validate_call_target(module, instruction, source, function)?;
    if *tail_call_instruction != source
        || !matches!(
            instruction,
            Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. }
        )
        || call_target(module, instruction, function) != *target
    {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    }
    let mut transfer = success_transfer(instruction);
    transfer.frame = FrameTransfer::ProofDependent {
        proof: proof.clone(),
    };
    Ok(vec![Outcome {
        edge: ControlFlowEdge {
            source,
            target: None,
            kind: ControlFlowEdgeKind::TailTransfer {
                target: target.clone(),
            },
            transfer,
        },
        target_state: None,
    }])
}

fn branch_failure_outcome(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    source: InstructionOffset,
    fail: Label,
    state: &StructuralState,
) -> Result<Outcome, AnalysisError> {
    let target =
        module
            .label_offsets
            .get(&fail)
            .copied()
            .ok_or(AnalysisError::NonLocalControlTarget {
                instruction: source,
                label: fail,
            })?;
    if range.contains(&target) {
        return Ok(Outcome {
            edge: ControlFlowEdge {
                source,
                target: Some(InstructionOffset::new(target)),
                kind: ControlFlowEdgeKind::BranchFailure,
                transfer: failure_transfer(instruction),
            },
            target_state: Some(state.clone().into()),
        });
    }
    if is_function_clause_prologue(module, range, target) {
        return exception_outcome_with_clobber(
            source,
            state,
            failure_x_clobber(instruction),
            FloatRegisterClobber::Preserve,
        );
    }
    Err(AnalysisError::NonLocalControlTarget {
        instruction: source,
        label: fail,
    })
}

fn is_function_clause_prologue(module: &DreamModule, range: &Range<usize>, target: usize) -> bool {
    target < range.start
        && module.instructions[target..range.start]
            .iter()
            .any(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        && module.instructions[target..range.start]
            .iter()
            .all(|instruction| {
                matches!(
                    instruction,
                    Instruction::Label { .. }
                        | Instruction::Line { .. }
                        | Instruction::DebugLine { .. }
                        | Instruction::FuncInfo { .. }
                )
            })
}

fn analyze_jump(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    source: InstructionOffset,
    state: &StructuralState,
) -> Result<Vec<Outcome>, AnalysisError> {
    let mut outcomes = Vec::new();
    match instruction {
        Instruction::SelectVal { fail, cases, .. } => {
            for (index, (_, label)) in cases.iter().enumerate() {
                let index = u32::try_from(index).map_err(|_| AnalysisError::IndexOverflow)?;
                outcomes.push(jump_outcome(
                    module,
                    range,
                    source,
                    *label,
                    ControlFlowEdgeKind::SelectCase { index },
                    empty_transfer(),
                    state.clone(),
                )?);
            }
            outcomes.push(jump_outcome(
                module,
                range,
                source,
                *fail,
                ControlFlowEdgeKind::SelectDefault,
                empty_transfer(),
                state.clone(),
            )?);
        }
        Instruction::SelectTupleArity { fail, cases, .. } => {
            for (index, (_, label)) in cases.iter().enumerate() {
                let index = u32::try_from(index).map_err(|_| AnalysisError::IndexOverflow)?;
                outcomes.push(jump_outcome(
                    module,
                    range,
                    source,
                    *label,
                    ControlFlowEdgeKind::SelectCase { index },
                    empty_transfer(),
                    state.clone(),
                )?);
            }
            outcomes.push(jump_outcome(
                module,
                range,
                source,
                *fail,
                ControlFlowEdgeKind::SelectDefault,
                empty_transfer(),
                state.clone(),
            )?);
        }
        Instruction::Jump { label } => outcomes.push(jump_outcome(
            module,
            range,
            source,
            *label,
            ControlFlowEdgeKind::Jump,
            empty_transfer(),
            state.clone(),
        )?),
        Instruction::LoopRecEnd { start } => outcomes.push(local_outcome(
            module,
            range,
            source,
            *start,
            ControlFlowEdgeKind::Jump,
            empty_transfer(),
            state.clone(),
        )?),
        Instruction::BsMatch { fail, commands, .. }
            if commands
                .iter()
                .any(|command| matches!(command, BsMatchCommand::NeverMatches)) =>
        {
            if *fail == Label::NO_FAIL {
                outcomes.push(exception_outcome(instruction, source, state)?);
            } else {
                outcomes.push(branch_failure_outcome(
                    module,
                    range,
                    instruction,
                    source,
                    *fail,
                    state,
                )?);
            }
        }
        _ => unreachable!("InstructionFlow::Jump must name a jump instruction"),
    }
    Ok(outcomes)
}

fn jump_outcome(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    label: Label,
    kind: ControlFlowEdgeKind,
    transfer: LogicalRegisterTransfer,
    target_state: StructuralState,
) -> Result<Outcome, AnalysisError> {
    let target =
        module
            .label_offsets
            .get(&label)
            .copied()
            .ok_or(AnalysisError::NonLocalControlTarget {
                instruction: source,
                label,
            })?;
    if range.contains(&target) {
        return Ok(Outcome {
            edge: ControlFlowEdge {
                source,
                target: Some(InstructionOffset::new(target)),
                kind,
                transfer,
            },
            target_state: Some(target_state.into()),
        });
    }
    if is_function_clause_prologue(module, range, target) {
        return exception_outcome_with_clobber(
            source,
            &target_state,
            transfer.x_clobber,
            transfer.float_clobber,
        );
    }
    Err(AnalysisError::NonLocalControlTarget {
        instruction: source,
        label,
    })
}

fn analyze_suspend(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    source: InstructionOffset,
    state: &StructuralState,
) -> Result<Vec<Outcome>, AnalysisError> {
    let resume_transfer = LogicalRegisterTransfer {
        term_definitions: Box::new([]),
        float_definitions: Box::new([]),
        x_clobber: XRegisterClobber::From(0),
        float_clobber: FloatRegisterClobber::All,
        frame: FrameTransfer::Preserve,
    };
    match instruction {
        Instruction::Wait { start } => Ok(vec![local_outcome(
            module,
            range,
            source,
            *start,
            ControlFlowEdgeKind::Resume {
                kind: ResumeKind::Message,
            },
            resume_transfer,
            state.clone(),
        )?]),
        Instruction::WaitTimeout { start, timeout } => {
            let mut outcomes = vec![local_outcome(
                module,
                range,
                source,
                *start,
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::Message,
                },
                resume_transfer.clone(),
                state.clone(),
            )?];
            match timeout_outcomes(Some(module), timeout) {
                TimeoutOutcomes::Message => {}
                TimeoutOutcomes::MessageAndTimeout => {
                    let target = next_offset(range, source)?;
                    outcomes.push(Outcome {
                        edge: ControlFlowEdge {
                            source,
                            target: Some(target),
                            kind: ControlFlowEdgeKind::Resume {
                                kind: ResumeKind::Timeout,
                            },
                            transfer: resume_transfer,
                        },
                        target_state: Some(state.clone().into()),
                    });
                }
                TimeoutOutcomes::MessageAndException => {
                    outcomes.push(exception_outcome_with_clobber(
                        source,
                        state,
                        XRegisterClobber::From(0),
                        FloatRegisterClobber::All,
                    )?);
                }
                TimeoutOutcomes::MessageTimeoutAndException => {
                    let target = next_offset(range, source)?;
                    outcomes.push(Outcome {
                        edge: ControlFlowEdge {
                            source,
                            target: Some(target),
                            kind: ControlFlowEdgeKind::Resume {
                                kind: ResumeKind::Timeout,
                            },
                            transfer: resume_transfer,
                        },
                        target_state: Some(state.clone().into()),
                    });
                    outcomes.push(exception_outcome_with_clobber(
                        source,
                        state,
                        XRegisterClobber::From(0),
                        FloatRegisterClobber::All,
                    )?);
                }
            }
            Ok(outcomes)
        }
        _ => unreachable!("InstructionFlow::Suspend must name a wait instruction"),
    }
}

fn local_outcome(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    label: Label,
    kind: ControlFlowEdgeKind,
    transfer: LogicalRegisterTransfer,
    target_state: StructuralState,
) -> Result<Outcome, AnalysisError> {
    let target = local_label_target(module, range, source, label)?;
    Ok(Outcome {
        edge: ControlFlowEdge {
            source,
            target: Some(target),
            kind,
            transfer,
        },
        target_state: Some(target_state.into()),
    })
}

fn local_label_target(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    label: Label,
) -> Result<InstructionOffset, AnalysisError> {
    let target = module
        .label_offsets
        .get(&label)
        .copied()
        .filter(|target| range.contains(target))
        .ok_or(AnalysisError::NonLocalControlTarget {
            instruction: source,
            label,
        })?;
    Ok(InstructionOffset::new(target))
}

fn next_offset(
    range: &Range<usize>,
    source: InstructionOffset,
) -> Result<InstructionOffset, AnalysisError> {
    let target = source
        .index()
        .checked_add(1)
        .filter(|target| *target < range.end)
        .ok_or(AnalysisError::MissingFallThrough {
            instruction: source,
        })?;
    Ok(InstructionOffset::new(target))
}

fn structural_transition(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    state: &StructuralState,
    source: InstructionOffset,
) -> Result<StructuralState, AnalysisError> {
    let mut next = state.clone();
    match instruction {
        Instruction::Allocate { stack_need, .. } | Instruction::AllocateHeap { stack_need, .. } => {
            require_no_frame(state.frame, source)?;
            next.frame = InternalFrameState::Open(OpenFrame {
                slots: *stack_need,
                removed: 0,
            });
        }
        Instruction::Deallocate { n } => {
            require_no_handlers(state, source)?;
            require_exact_frame(state.frame, *n, source)?;
            next.frame = InternalFrameState::NoFrame;
        }
        Instruction::Trim { words, remaining } => {
            let frame = require_open_frame(state.frame, source)?;
            let Some(expected) = words.checked_add(*remaining) else {
                return Err(AnalysisError::InvalidTrim {
                    instruction: source,
                    words: *words,
                    remaining: *remaining,
                    actual: frame.slots,
                });
            };
            if expected != frame.slots {
                return Err(AnalysisError::InvalidTrim {
                    instruction: source,
                    words: *words,
                    remaining: *remaining,
                    actual: frame.slots,
                });
            }
            let removed = frame
                .removed
                .checked_add(u32::from(*words))
                .ok_or(AnalysisError::IndexOverflow)?;
            let new_frame = OpenFrame {
                slots: *remaining,
                removed,
            };
            for handler in &state.handlers {
                if public_handler(*handler, InternalFrameState::Open(new_frame)).is_err() {
                    return Err(AnalysisError::HandlerMismatch {
                        instruction: source,
                        kind: handler.kind,
                        tag: public_handler(*handler, state.frame)?.tag,
                    });
                }
            }
            next.frame = InternalFrameState::Open(new_frame);
        }
        Instruction::Catch { y, fail } => {
            install_handler(
                module,
                range,
                &mut next,
                source,
                *y,
                *fail,
                HandlerKind::Catch,
            )?;
        }
        Instruction::Try { y, fail } => {
            install_handler(
                module,
                range,
                &mut next,
                source,
                *y,
                *fail,
                HandlerKind::Try,
            )?;
        }
        Instruction::CatchEnd { y } => {
            consume_handler(&mut next, source, HandlerKind::Catch, *y)?;
        }
        Instruction::TryCase { y } | Instruction::TryEnd { y } => {
            consume_handler(&mut next, source, HandlerKind::Try, *y)?;
        }
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => {
            require_open_frame(state.frame, source)?;
        }
        Instruction::CallOnly { .. }
        | Instruction::CallExtOnly { .. }
        | Instruction::NifStartBifIntercept { .. } => {
            require_no_handlers(state, source)?;
            require_no_frame(state.frame, source)?;
        }
        Instruction::CallFunLast { dealloc, .. }
        | Instruction::CallFun2Last { dealloc, .. }
        | Instruction::ApplyLast { dealloc, .. } => {
            require_no_handlers(state, source)?;
            require_exact_frame(state.frame, *dealloc, source)?;
            next.frame = InternalFrameState::NoFrame;
        }
        Instruction::Return => {
            require_no_handlers(state, source)?;
            require_no_frame(state.frame, source)?;
        }
        _ => {}
    }
    Ok(next)
}

fn install_handler(
    module: &DreamModule,
    range: &Range<usize>,
    state: &mut StructuralState,
    source: InstructionOffset,
    tag: u16,
    fail: Label,
    kind: HandlerKind,
) -> Result<(), AnalysisError> {
    let frame = require_open_frame(state.frame, source)?;
    if tag >= frame.slots {
        return Err(AnalysisError::InvalidYRegister {
            instruction: source,
            register: tag,
            frame: state.frame.public(),
        });
    }
    let target = local_label_target(module, range, source, fail)?;
    let slot_coordinate = frame
        .removed
        .checked_add(u32::from(tag))
        .ok_or(AnalysisError::IndexOverflow)?;
    state.handlers.push(InternalHandler {
        kind,
        target,
        slot_coordinate,
        restore_frame: frame,
    });
    Ok(())
}

fn consume_handler(
    state: &mut StructuralState,
    source: InstructionOffset,
    kind: HandlerKind,
    tag: u16,
) -> Result<(), AnalysisError> {
    let Some(handler) = state.handlers.last().copied() else {
        return Err(AnalysisError::HandlerMismatch {
            instruction: source,
            kind,
            tag,
        });
    };
    let current = public_handler(handler, state.frame)?;
    if current.kind != kind || current.tag != tag {
        return Err(AnalysisError::HandlerMismatch {
            instruction: source,
            kind,
            tag,
        });
    }
    state.handlers.pop();
    Ok(())
}

fn require_open_frame(
    frame: InternalFrameState,
    source: InstructionOffset,
) -> Result<OpenFrame, AnalysisError> {
    match frame {
        InternalFrameState::Open(frame) => Ok(frame),
        InternalFrameState::NoFrame => Err(AnalysisError::ExpectedOpenFrame {
            instruction: source,
        }),
    }
}

fn validate_call_target(
    module: &DreamModule,
    instruction: &Instruction,
    source: InstructionOffset,
    function: &Mfa,
) -> Result<(), AnalysisError> {
    let valid = match instruction {
        Instruction::Call { arity, label } | Instruction::CallOnly { arity, label } => module
            .functions
            .iter()
            .any(|function| function.entry == *label && function.arity == *arity),
        Instruction::CallExt { arity, dest } | Instruction::CallExtOnly { arity, dest } => {
            *arity == dest.arity
        }
        Instruction::NifStartBifIntercept { arity, .. } => *arity == function.arity,
        Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::CallFunLast { .. }
        | Instruction::CallFun2Last { .. }
        | Instruction::Apply { .. }
        | Instruction::ApplyLast { .. } => true,
        _ => return Ok(()),
    };
    if valid {
        Ok(())
    } else {
        Err(AnalysisError::InvalidCallTarget {
            instruction: source,
            target: call_target(module, instruction, function),
        })
    }
}

fn require_no_frame(
    frame: InternalFrameState,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    match frame {
        InternalFrameState::NoFrame => Ok(()),
        InternalFrameState::Open(_) => Err(AnalysisError::ExpectedNoFrame {
            instruction: source,
            actual: frame.public(),
        }),
    }
}

fn require_exact_frame(
    frame: InternalFrameState,
    expected: u16,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    let actual = require_open_frame(frame, source)?.slots;
    if actual == expected {
        Ok(())
    } else {
        Err(AnalysisError::WrongFrameSize {
            instruction: source,
            expected,
            actual,
        })
    }
}

fn require_no_handlers(
    state: &StructuralState,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    if state.handlers.is_empty() {
        Ok(())
    } else {
        Err(AnalysisError::ActiveHandlerAtExit {
            instruction: source,
        })
    }
}

fn validate_term_uses(
    instruction: &Instruction,
    frame: InternalFrameState,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    let mut invalid = None;
    instruction.visit_term_register_uses(&mut |register| {
        if invalid.is_none() {
            invalid = invalid_y(register, frame);
        }
    });
    if let Some(register) = invalid {
        Err(AnalysisError::InvalidYRegister {
            instruction: source,
            register,
            frame: frame.public(),
        })
    } else {
        Ok(())
    }
}

fn validate_term_definitions(
    instruction: &Instruction,
    frame: InternalFrameState,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    let mut invalid = None;
    instruction.visit_term_register_defs(&mut |register| {
        if invalid.is_none() {
            invalid = invalid_y(register, frame);
        }
    });
    if let Some(register) = invalid {
        Err(AnalysisError::InvalidYRegister {
            instruction: source,
            register,
            frame: frame.public(),
        })
    } else {
        Ok(())
    }
}

fn invalid_y(register: Register, frame: InternalFrameState) -> Option<u16> {
    let Register::Y(index) = register else {
        return None;
    };
    match frame {
        InternalFrameState::Open(frame) if index < frame.slots => None,
        InternalFrameState::NoFrame | InternalFrameState::Open(_) => Some(index),
    }
}

fn exception_outcome(
    instruction: &Instruction,
    source: InstructionOffset,
    state: &StructuralState,
) -> Result<Outcome, AnalysisError> {
    exception_outcome_with_clobber(
        source,
        state,
        exceptional_x_clobber(instruction),
        exceptional_float_clobber(instruction),
    )
}

fn exception_outcome_with_clobber(
    source: InstructionOffset,
    state: &StructuralState,
    x_clobber: XRegisterClobber,
    float_clobber: FloatRegisterClobber,
) -> Result<Outcome, AnalysisError> {
    let Some(handler) = state.handlers.last().copied() else {
        return Ok(Outcome {
            edge: ControlFlowEdge {
                source,
                target: None,
                kind: ControlFlowEdgeKind::ExceptionEscape,
                transfer: LogicalRegisterTransfer {
                    term_definitions: Box::new([]),
                    float_definitions: Box::new([]),
                    x_clobber,
                    float_clobber,
                    frame: FrameTransfer::Preserve,
                },
            },
            target_state: None,
        });
    };
    let source_frame = require_open_frame(state.frame, source)?;
    let restore = frame_restore(source_frame, handler.restore_frame)?;
    let mut restored = state.clone();
    restored.frame = InternalFrameState::Open(handler.restore_frame);
    for active in &restored.handlers {
        public_handler(*active, restored.frame)?;
    }
    Ok(Outcome {
        edge: ControlFlowEdge {
            source,
            target: Some(handler.target),
            kind: ControlFlowEdgeKind::ExceptionToHandler { kind: handler.kind },
            transfer: LogicalRegisterTransfer {
                term_definitions: vec![
                    Register::X(0),
                    Register::X(1),
                    Register::X(2),
                    Register::X(3),
                ]
                .into_boxed_slice(),
                float_definitions: Box::new([]),
                x_clobber,
                float_clobber,
                frame: FrameTransfer::Restore(restore),
            },
        },
        target_state: Some(restored.into()),
    })
}

fn frame_restore(source: OpenFrame, restored: OpenFrame) -> Result<FrameRestore, AnalysisError> {
    let source_extent = source
        .removed
        .checked_add(u32::from(source.slots))
        .ok_or(AnalysisError::IndexOverflow)?;
    let restored_extent = restored
        .removed
        .checked_add(u32::from(restored.slots))
        .ok_or(AnalysisError::IndexOverflow)?;
    let trimmed_slots = source
        .removed
        .checked_sub(restored.removed)
        .and_then(|slots| u16::try_from(slots).ok())
        .ok_or(AnalysisError::IndexOverflow)?;
    if source_extent != restored_extent
        || restored.slots.checked_sub(trimmed_slots) != Some(source.slots)
    {
        return Err(AnalysisError::IndexOverflow);
    }
    FrameRestore::new(source.slots, restored.slots).ok_or(AnalysisError::IndexOverflow)
}

fn success_transfer(instruction: &Instruction) -> LogicalRegisterTransfer {
    let mut term_definitions = Vec::new();
    instruction.visit_term_register_defs(&mut |register| term_definitions.push(register));
    let mut float_definitions = Vec::new();
    instruction.visit_float_register_defs(&mut |register| float_definitions.push(register));
    LogicalRegisterTransfer {
        term_definitions: term_definitions.into_boxed_slice(),
        float_definitions: float_definitions.into_boxed_slice(),
        x_clobber: success_x_clobber(instruction),
        float_clobber: success_float_clobber(instruction),
        frame: success_frame_transfer(instruction),
    }
}

fn failure_transfer(instruction: &Instruction) -> LogicalRegisterTransfer {
    LogicalRegisterTransfer {
        term_definitions: Box::new([]),
        float_definitions: Box::new([]),
        x_clobber: failure_x_clobber(instruction),
        float_clobber: FloatRegisterClobber::Preserve,
        frame: FrameTransfer::Preserve,
    }
}

fn empty_transfer() -> LogicalRegisterTransfer {
    LogicalRegisterTransfer {
        term_definitions: Box::new([]),
        float_definitions: Box::new([]),
        x_clobber: XRegisterClobber::Preserve,
        float_clobber: FloatRegisterClobber::Preserve,
        frame: FrameTransfer::Preserve,
    }
}

fn success_x_clobber(instruction: &Instruction) -> XRegisterClobber {
    match instruction {
        Instruction::Allocate { live, .. } | Instruction::AllocateHeap { live, .. } => {
            XRegisterClobber::From(u32::from(*live))
        }
        Instruction::TestHeap { live, .. }
        | Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. }
        | Instruction::PutRecord { live, .. }
        | Instruction::PutMapAssoc { live, .. }
        | Instruction::PutMapExact { live, .. }
        | Instruction::BsGetTail { live, .. }
        | Instruction::BsGetInteger2 { live, .. }
        | Instruction::BsGetFloat2 { live, .. }
        | Instruction::BsGetBinary2 { live, .. }
        | Instruction::BsGetPosition { live, .. }
        | Instruction::BsCreateBin { live, .. } => XRegisterClobber::From(*live),
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
            live,
            ..
        }
        | Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
            live,
            ..
        } => XRegisterClobber::From(*live),
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Resume,
            ..
        }
        | Instruction::BsStartMatch3 {
            mode: BsStartMode::Resume,
            ..
        } => XRegisterClobber::Preserve,
        Instruction::BsMatch { commands, .. } => commands
            .iter()
            .filter_map(bs_match_live)
            .min()
            .map_or(XRegisterClobber::Preserve, XRegisterClobber::From),
        Instruction::BuildStacktrace => XRegisterClobber::From(1),
        Instruction::TryCase { .. } => XRegisterClobber::From(3),
        Instruction::Call { .. }
        | Instruction::CallOnly { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallExtOnly { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::CallFunLast { .. }
        | Instruction::CallFun2Last { .. }
        | Instruction::Apply { .. }
        | Instruction::ApplyLast { .. }
        | Instruction::NifStartBifIntercept { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => XRegisterClobber::From(0),
        _ => XRegisterClobber::Preserve,
    }
}

fn failure_x_clobber(instruction: &Instruction) -> XRegisterClobber {
    match instruction {
        Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. }
        | Instruction::BsCreateBin { live, .. } => XRegisterClobber::From(*live),
        _ => XRegisterClobber::Preserve,
    }
}

fn success_float_clobber(instruction: &Instruction) -> FloatRegisterClobber {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallOnly { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallExtOnly { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::CallFunLast { .. }
        | Instruction::CallFun2Last { .. }
        | Instruction::Apply { .. }
        | Instruction::ApplyLast { .. }
        | Instruction::NifStartBifIntercept { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => FloatRegisterClobber::All,
        _ => FloatRegisterClobber::Preserve,
    }
}

fn exceptional_x_clobber(instruction: &Instruction) -> XRegisterClobber {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => XRegisterClobber::From(0),
        Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. }
        | Instruction::BsCreateBin { live, .. } => XRegisterClobber::From(*live),
        _ => XRegisterClobber::Preserve,
    }
}

fn exceptional_float_clobber(instruction: &Instruction) -> FloatRegisterClobber {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => FloatRegisterClobber::All,
        _ => FloatRegisterClobber::Preserve,
    }
}

fn success_frame_transfer(instruction: &Instruction) -> FrameTransfer {
    match instruction {
        Instruction::Allocate { stack_need, .. } | Instruction::AllocateHeap { stack_need, .. } => {
            FrameTransfer::Open { slots: *stack_need }
        }
        Instruction::Deallocate { n } => FrameTransfer::Close { slots: *n },
        Instruction::Trim { words, remaining } => FrameTransfer::Trim {
            words: *words,
            remaining: *remaining,
        },
        Instruction::CallFunLast { dealloc, .. }
        | Instruction::CallFun2Last { dealloc, .. }
        | Instruction::ApplyLast { dealloc, .. } => FrameTransfer::Close { slots: *dealloc },
        _ => FrameTransfer::Preserve,
    }
}

fn runtime_completion_edge(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::GcBif1 { .. }
            | Instruction::GcBif2 { .. }
            | Instruction::GcBif3 { .. }
            | Instruction::Bif1 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::Send
            | Instruction::BsInitWritable
            | Instruction::RawRaise
    )
}

fn instruction_may_raise(module: &DreamModule, instruction: &Instruction) -> bool {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::Fconv { .. }
        | Instruction::RawRaise => true,
        Instruction::WaitTimeout { timeout, .. } => timeout_can_raise(Some(module), timeout),
        _ => false,
    }
}

fn branch_fail_label(instruction: &Instruction) -> Label {
    match instruction {
        Instruction::IsEqExact { fail, .. }
        | Instruction::IsGe { fail, .. }
        | Instruction::IsLt { fail, .. }
        | Instruction::IsInteger { fail, .. }
        | Instruction::IsAtom { fail, .. }
        | Instruction::GcBif2 { fail, .. }
        | Instruction::GcBif1 { fail, .. }
        | Instruction::GcBif3 { fail, .. }
        | Instruction::Bif2 { fail, .. }
        | Instruction::Bif1 { fail, .. }
        | Instruction::Bif3 { fail, .. }
        | Instruction::IsTaggedTuple { fail, .. }
        | Instruction::IsPid { fail, .. }
        | Instruction::IsList { fail, .. }
        | Instruction::IsNil { fail, .. }
        | Instruction::IsAnyNativeRecord { fail, .. }
        | Instruction::IsNativeRecord { fail, .. }
        | Instruction::GetRecordElements { fail, .. }
        | Instruction::IsRecordAccessible { fail, .. }
        | Instruction::GetRecordField { fail, .. }
        | Instruction::PutRecord { fail, .. }
        | Instruction::LoopRec { fail, .. }
        | Instruction::GetMapElements { fail, .. }
        | Instruction::HasMapFields { fail, .. }
        | Instruction::PutMapAssoc { fail, .. }
        | Instruction::PutMapExact { fail, .. }
        | Instruction::IsMap { fail, .. }
        | Instruction::IsTuple { fail, .. }
        | Instruction::IsNonemptyList { fail, .. }
        | Instruction::TestArity { fail, .. }
        | Instruction::BsMatch { fail, .. }
        | Instruction::BsSkipBits2 { fail, .. }
        | Instruction::BsTestTail2 { fail, .. }
        | Instruction::BsMatchString { fail, .. }
        | Instruction::BsGetInteger2 { fail, .. }
        | Instruction::BsGetFloat2 { fail, .. }
        | Instruction::BsGetBinary2 { fail, .. }
        | Instruction::BsCreateBin { fail, .. }
        | Instruction::BsGetUtf8 { fail, .. }
        | Instruction::BsGetUtf16 { fail, .. }
        | Instruction::BsGetUtf32 { fail, .. }
        | Instruction::BsSkipUtf8 { fail, .. }
        | Instruction::BsSkipUtf16 { fail, .. }
        | Instruction::BsSkipUtf32 { fail, .. }
        | Instruction::Fadd { fail, .. }
        | Instruction::Fsub { fail, .. }
        | Instruction::Fmul { fail, .. }
        | Instruction::Fdiv { fail, .. }
        | Instruction::Fnegate { fail, .. }
        | Instruction::IsNeExact { fail, .. }
        | Instruction::IsEq { fail, .. }
        | Instruction::IsNe { fail, .. }
        | Instruction::IsFloat { fail, .. }
        | Instruction::IsNumber { fail, .. }
        | Instruction::IsReference { fail, .. }
        | Instruction::IsPort { fail, .. }
        | Instruction::IsBinary { fail, .. }
        | Instruction::IsFunction { fail, .. }
        | Instruction::IsFunction2 { fail, .. }
        | Instruction::IsBoolean { fail, .. }
        | Instruction::IsBitstring { fail, .. } => *fail,
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Branch(fail),
            ..
        }
        | Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(fail),
            ..
        } => *fail,
        _ => unreachable!("InstructionFlow::Branch must carry one failure label"),
    }
}

fn call_target(
    module: &DreamModule,
    instruction: &Instruction,
    containing_function: &Mfa,
) -> CallTarget {
    match instruction {
        Instruction::Call { arity, label } | Instruction::CallOnly { arity, label } => {
            CallTarget::Local {
                label: *label,
                arity: *arity,
            }
        }
        Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
            CallTarget::External {
                target: Mfa::new(
                    module.own_atom(dest.module).clone(),
                    module.own_atom(dest.function).clone(),
                    dest.arity,
                ),
            }
        }
        Instruction::NifStartBifIntercept { .. } => CallTarget::Bif {
            target: containing_function.clone(),
        },
        Instruction::CallFun { arity }
        | Instruction::CallFun2 { arity, .. }
        | Instruction::CallFunLast { arity, .. }
        | Instruction::CallFun2Last { arity, .. } => CallTarget::Fun { arity: *arity },
        Instruction::Apply { arity } | Instruction::ApplyLast { arity, .. } => {
            CallTarget::Apply { arity: *arity }
        }
        _ => unreachable!("call flow must name a call target"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use erly_symbols::Atom;

    use super::*;

    fn literal_int(value: i64) -> Operand {
        Operand::Literal(Box::new(crate::ModuleValue::Small(value)))
    }

    #[test]
    fn receive_timeout_literal_outcomes_share_the_runtime_bound() {
        let maximum = crate::MAX_RECEIVE_TIMEOUT_MS as i64;
        assert_eq!(
            timeout_outcomes(None, &literal_int(maximum)),
            TimeoutOutcomes::MessageAndTimeout
        );
        assert!(!timeout_can_raise(None, &literal_int(maximum)));

        let above = literal_int(maximum + 1);
        assert_eq!(
            timeout_outcomes(None, &above),
            TimeoutOutcomes::MessageAndException
        );
        assert!(timeout_can_raise(None, &above));
    }

    fn catch_end_module(initialize_frame: bool, may_raise: bool) -> (DreamModule, usize) {
        let module_atom = Atom::from_utf8(b"catch_end_facts").unwrap();
        let function_atom = Atom::from_utf8(b"run").unwrap();
        let atom_image =
            crate::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
                .unwrap();
        let module_name = atom_image.locus_of(&module_atom).unwrap();
        let function_name = atom_image.locus_of(&function_atom).unwrap();
        let mut labels = crate::LabelOffsets::new();
        labels.insert(Label(1), 0);
        let mut instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Allocate {
                stack_need: 2,
                live: 0,
            },
        ];
        if initialize_frame {
            instructions.push(Instruction::InitYregs { regs: vec![1] });
        }
        instructions.push(Instruction::Catch {
            y: 0,
            fail: Label(2),
        });
        if may_raise {
            instructions.push(Instruction::Send);
        }
        instructions.push(Instruction::Jump { label: Label(3) });
        let handler = instructions.len();
        labels.insert(Label(2), handler);
        instructions.push(Instruction::Label { n: 2 });
        instructions.push(Instruction::Jump { label: Label(3) });
        let catch_end = instructions.len();
        labels.insert(Label(3), catch_end);
        instructions.push(Instruction::Label { n: 3 });
        instructions.push(Instruction::CatchEnd { y: 0 });
        instructions.push(Instruction::Deallocate { n: 2 });
        instructions.push(Instruction::Return);
        let catch_end = catch_end + 1;
        (
            DreamModule::with_defaults(
                atom_image,
                module_name,
                vec![FunctionIr {
                    name: function_name,
                    arity: 2,
                    entry: Label(1),
                }],
                instructions,
                labels,
            ),
            catch_end,
        )
    }

    #[test]
    fn catch_end_sites_require_exception_path_frame_safety() {
        let (module, catch_end) = catch_end_module(true, true);
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("initialized exception path is analyzable");
        let instruction = facts
            .instruction(InstructionOffset::new(catch_end))
            .expect("catch_end remains in the canonical range");
        assert_eq!(instruction.internal_subsites().len(), 2);
        assert_eq!(
            instruction.internal_subsites()[0].site().subsite(),
            InstructionSubsite::CatchEndStacktrace
        );
        assert_eq!(
            instruction.internal_subsites()[1].site().subsite(),
            InstructionSubsite::CatchEndExitTuple
        );
        for subsite in instruction.internal_subsites() {
            assert_eq!(subsite.actions().len(), 1);
            assert_eq!(subsite.actions()[0].source, subsite.site());
            assert_eq!(
                subsite.actions()[0].target.map(InstructionSite::offset),
                Some(InstructionOffset::new(catch_end + 1))
            );
        }
        assert!(!facts.unresolved_outcomes().iter().any(|proof| {
            matches!(
                proof,
                UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                    instruction,
                    subsite:
                        InstructionSubsite::CatchEndStacktrace
                        | InstructionSubsite::CatchEndExitTuple,
                    ..
                } if *instruction == InstructionOffset::new(catch_end)
            )
        }));
    }

    #[test]
    fn catch_end_without_an_exception_path_has_no_internal_sites() {
        let (module, catch_end) = catch_end_module(true, false);
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("normal catch path is analyzable");
        let instruction = facts
            .instruction(InstructionOffset::new(catch_end))
            .expect("catch_end remains in the canonical range");
        assert!(instruction.internal_subsites().is_empty());
        assert!(!facts.unresolved_outcomes().iter().any(|proof| {
            matches!(
                proof,
                UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                    instruction,
                    subsite:
                        InstructionSubsite::CatchEndStacktrace
                        | InstructionSubsite::CatchEndExitTuple,
                    ..
                } if *instruction == InstructionOffset::new(catch_end)
            )
        }));
    }

    #[test]
    fn catch_end_rejects_an_exception_path_with_an_uninitialized_y_slot() {
        let (module, catch_end) = catch_end_module(false, true);
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("uninitialized frame remains structurally analyzable");
        let instruction = facts
            .instruction(InstructionOffset::new(catch_end))
            .expect("catch_end remains in the canonical range");
        assert!(instruction.internal_subsites().is_empty());
        assert!(facts.unresolved_outcomes().iter().any(|proof| {
            matches!(
                proof,
                UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                    instruction,
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
                } if *instruction == InstructionOffset::new(catch_end)
            )
        }));
    }

    #[test]
    fn collector_safety_keeps_exception_setup_and_restore_exact() {
        let mut state = CollectorSafetyKnown::entry(0);
        set_collector_register_safe(&mut state, Register::Y(0), true);
        let restore = FrameRestore::new(1, 2).expect("larger handler frame restores");
        assert!(state.apply_frame_transfer(&FrameTransfer::Restore(restore)));
        assert_eq!(state.register_safe(Register::Y(0)), Some(false));
        assert_eq!(state.register_safe(Register::Y(1)), Some(true));

        let edge = ControlFlowEdge {
            source: InstructionOffset::new(0),
            target: Some(InstructionOffset::new(1)),
            kind: ControlFlowEdgeKind::ExceptionToHandler {
                kind: HandlerKind::Catch,
            },
            transfer: LogicalRegisterTransfer {
                term_definitions: Box::from([
                    Register::X(0),
                    Register::X(1),
                    Register::X(2),
                    Register::X(3),
                ]),
                float_definitions: Box::new([]),
                x_clobber: XRegisterClobber::From(0),
                float_clobber: FloatRegisterClobber::All,
                frame: FrameTransfer::Preserve,
            },
        };
        let RawCollectorSafetyState::Known(state) =
            transfer_collector_safety(&Instruction::Send, state, &edge)
        else {
            panic!("known exception transfer remains collector-safe");
        };
        assert_eq!(state.exception_marker, ExceptionMarker::Always);
        for index in 0..=3 {
            assert_eq!(state.register_safe(Register::X(index)), Some(true));
        }
        assert!(!state.all_exceptional_y_safe(2));
        assert!(bit(&state.exceptional_y_safe, 1));
    }

    #[test]
    fn collector_safety_rejects_loader_scratch_without_guessing() {
        let edge = ControlFlowEdge {
            source: InstructionOffset::new(0),
            target: Some(InstructionOffset::new(1)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer: empty_transfer(),
        };
        let result = transfer_collector_safety(
            &Instruction::Move {
                src: Operand::Register(Register::X(1023)),
                dst: Register::X(0),
            },
            CollectorSafetyKnown::entry(0),
            &edge,
        );
        assert_eq!(result, RawCollectorSafetyState::ProofUnavailable);
    }

    #[test]
    fn collector_safety_accepts_y1023_and_rejects_y1024() {
        let mut state = CollectorSafetyKnown::entry(0);
        assert!(set_collector_register_safe(
            &mut state,
            Register::Y(1023),
            true
        ));
        assert_eq!(state.register_safe(Register::Y(1023)), Some(true));
        assert!(!set_collector_register_safe(
            &mut state,
            Register::Y(1024),
            true
        ));
        assert_eq!(state.register_safe(Register::Y(1024)), None);

        let edge = ControlFlowEdge {
            source: InstructionOffset::new(0),
            target: Some(InstructionOffset::new(1)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer: empty_transfer(),
        };
        let RawCollectorSafetyState::Known(after_y1023) = transfer_collector_safety(
            &Instruction::Move {
                src: Operand::Register(Register::Y(1023)),
                dst: Register::X(0),
            },
            state,
            &edge,
        ) else {
            panic!("highest semantic Y register remains available");
        };
        assert_eq!(after_y1023.register_safe(Register::X(0)), Some(true));
        let result = transfer_collector_safety(
            &Instruction::Move {
                src: Operand::Register(Register::Y(1024)),
                dst: Register::X(0),
            },
            state,
            &edge,
        );
        assert_eq!(result, RawCollectorSafetyState::ProofUnavailable);
    }

    #[test]
    fn collector_safety_entry_rejects_an_implicit_loader_scratch_argument() {
        assert!(matches!(
            collector_safety_entry_state(1023),
            RawCollectorSafetyState::Known(_)
        ));
        assert_eq!(
            collector_safety_entry_state(1024),
            RawCollectorSafetyState::ProofUnavailable
        );
    }

    #[test]
    fn collector_safety_joins_definite_and_exceptional_facts_separately() {
        let mut safe = CollectorSafetyKnown::entry(0);
        set_collector_register_safe(&mut safe, Register::Y(0), true);
        let both_safe = safe.merge(safe);
        assert_eq!(both_safe.register_safe(Register::Y(0)), Some(true));
        let unsafe_join = CollectorSafetyKnown::entry(0);
        let merged = safe.merge(unsafe_join);
        assert_eq!(merged.register_safe(Register::Y(0)), Some(false));

        let mut exceptional = CollectorSafetyKnown::entry(0);
        set_collector_register_safe(&mut exceptional, Register::Y(0), true);
        exceptional.exception_marker = ExceptionMarker::Always;
        exceptional.exceptional_y_safe = exceptional.y_safe;
        let mixed = exceptional.merge(CollectorSafetyKnown::entry(0));
        assert_eq!(mixed.exception_marker, ExceptionMarker::Maybe);
        assert_eq!(mixed.register_safe(Register::Y(0)), Some(false));
        assert!(mixed.all_exceptional_y_safe(1));
    }

    #[test]
    fn collector_safety_proof_unavailability_flows_through_joins() {
        let known = RawCollectorSafetyState::Known(CollectorSafetyKnown::entry(0));
        let unavailable = RawCollectorSafetyState::ProofUnavailable;
        assert_eq!(
            merge_collector_safety_state(known, unavailable),
            RawCollectorSafetyState::ProofUnavailable
        );
        assert_eq!(
            merge_collector_safety_state(unavailable, known),
            RawCollectorSafetyState::ProofUnavailable
        );
    }

    #[test]
    fn collector_safety_models_allocation_moves_swaps_and_caller_clobbers() {
        let allocation = ControlFlowEdge {
            source: InstructionOffset::new(0),
            target: Some(InstructionOffset::new(1)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer: LogicalRegisterTransfer {
                term_definitions: Box::from([Register::Y(0), Register::Y(1)]),
                float_definitions: Box::new([]),
                x_clobber: XRegisterClobber::From(0),
                float_clobber: FloatRegisterClobber::Preserve,
                frame: FrameTransfer::Open { slots: 2 },
            },
        };
        let RawCollectorSafetyState::Known(mut state) = transfer_collector_safety(
            &Instruction::Allocate {
                stack_need: 2,
                live: 0,
            },
            CollectorSafetyKnown::entry(2),
            &allocation,
        ) else {
            panic!("allocation stays analyzable");
        };
        assert_eq!(state.register_safe(Register::Y(0)), Some(false));
        assert_eq!(state.register_safe(Register::Y(1)), Some(false));

        let init = ControlFlowEdge {
            source: InstructionOffset::new(1),
            target: Some(InstructionOffset::new(2)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer: empty_transfer(),
        };
        let RawCollectorSafetyState::Known(state_after_init) =
            transfer_collector_safety(&Instruction::InitYregs { regs: vec![0, 1] }, state, &init)
        else {
            panic!("initialization stays analyzable");
        };
        state = state_after_init;
        assert_eq!(state.register_safe(Register::Y(0)), Some(true));
        assert_eq!(state.register_safe(Register::Y(1)), Some(true));

        let RawCollectorSafetyState::Known(state_after_move) = transfer_collector_safety(
            &Instruction::Move {
                src: Operand::Register(Register::Y(0)),
                dst: Register::X(1),
            },
            state,
            &init,
        ) else {
            panic!("move stays analyzable");
        };
        let RawCollectorSafetyState::Known(state_after_swap) = transfer_collector_safety(
            &Instruction::Swap {
                a: Register::X(0),
                b: Register::X(1),
            },
            state_after_move,
            &init,
        ) else {
            panic!("swap stays analyzable");
        };
        assert_eq!(state_after_swap.register_safe(Register::X(0)), Some(true));
        assert_eq!(state_after_swap.register_safe(Register::X(1)), Some(false));

        let send = ControlFlowEdge {
            source: InstructionOffset::new(2),
            target: Some(InstructionOffset::new(3)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer: success_transfer(&Instruction::Send),
        };
        let RawCollectorSafetyState::Known(after_send) =
            transfer_collector_safety(&Instruction::Send, state_after_swap, &send)
        else {
            panic!("send result and invalidation are explicit");
        };
        assert_eq!(after_send.register_safe(Register::X(0)), Some(true));
        assert_eq!(after_send.register_safe(Register::X(1)), Some(true));
        assert_eq!(after_send.register_safe(Register::X(2)), Some(false));
    }

    #[test]
    fn collector_safety_trims_restores_and_clears_exception_markers() {
        let mut state = CollectorSafetyKnown::entry(0);
        set_collector_register_safe(&mut state, Register::Y(0), true);
        set_collector_register_safe(&mut state, Register::Y(1), false);
        set_collector_register_safe(&mut state, Register::Y(2), true);
        assert!(state.apply_frame_transfer(&FrameTransfer::Trim {
            words: 1,
            remaining: 2,
        }));
        assert_eq!(state.register_safe(Register::Y(0)), Some(false));
        assert_eq!(state.register_safe(Register::Y(1)), Some(true));
        assert!(state.apply_frame_transfer(&FrameTransfer::Restore(
            FrameRestore::new(2, 3).expect("restore shape is ordered"),
        )));
        assert_eq!(state.register_safe(Register::Y(0)), Some(false));
        assert_eq!(state.register_safe(Register::Y(1)), Some(false));
        assert_eq!(state.register_safe(Register::Y(2)), Some(true));

        state.exception_marker = ExceptionMarker::Always;
        state.exceptional_y_safe = state.y_safe;
        state.set_x_safe(1, true);
        let edge = ControlFlowEdge {
            source: InstructionOffset::new(0),
            target: Some(InstructionOffset::new(1)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer: success_transfer(&Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            }),
        };
        let RawCollectorSafetyState::Known(after_overwrite) = transfer_collector_safety(
            &Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            state,
            &edge,
        ) else {
            panic!("overwrite stays analyzable");
        };
        assert_eq!(after_overwrite.exception_marker, ExceptionMarker::Never);
    }

    #[test]
    fn collector_safety_workspace_tracks_rounding_peaks_and_limits() {
        let mut workspace = CollectorSafetyWorkspace::new(32);
        workspace
            .replace(0, 8)
            .expect("first rounded allocation fits");
        workspace
            .replace(8, 16)
            .expect("rounded replacement updates retained bytes");
        workspace
            .replace(0, 12)
            .expect("canonicalization peak includes old and new buffers");
        assert_eq!(workspace.retained, 28);
        assert_eq!(workspace.peak, 28);
        workspace
            .replace(16, 0)
            .expect("old raw buffer is released");
        assert_eq!(workspace.retained, 12);
        assert_eq!(
            workspace.replace(0, 21),
            Err(AnalysisError::CollectorSafetyResourceLimit)
        );
        assert_eq!(
            CollectorSafetyWorkspace::new(usize::MAX).replace(1, usize::MAX),
            Err(AnalysisError::CollectorSafetyResourceLimit)
        );
    }

    #[test]
    fn collector_safety_bounds_work_and_skips_functions_without_catch_end() {
        let mut work = 0;
        consume_collector_safety_work(&mut work, 1).expect("first edge fits the bound");
        assert_eq!(
            consume_collector_safety_work(&mut work, 1),
            Err(AnalysisError::CollectorSafetyResourceLimit)
        );

        let (mut module, catch_end) = catch_end_module(true, false);
        let structural = CompletedStructuralAnalysis {
            states: Vec::new(),
            edges_by_source: Vec::new(),
            traversal_order: (0..module.instructions.len()).collect(),
        };
        let range = 0..module.instructions.len();
        assert!(collector_safety_is_needed(&module, &range, &structural));
        module.instructions[catch_end] = Instruction::Label { n: 99 };
        assert!(!collector_safety_is_needed(&module, &range, &structural));
    }

    #[test]
    fn internal_subsite_analysis_observes_only_a_completed_structural_cfg() {
        let module_atom = Atom::from_utf8(b"completed_cfg").unwrap();
        let function_atom = Atom::from_utf8(b"run").unwrap();
        let atom_image =
            crate::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
                .unwrap();
        let module_name = atom_image.locus_of(&module_atom).unwrap();
        let function_name = atom_image.locus_of(&function_atom).unwrap();
        let mut labels = crate::LabelOffsets::new();
        labels.insert(Label(1), 0);
        labels.insert(Label(2), 4);
        labels.insert(Label(3), 7);
        labels.insert(Label(4), 10);
        let mut module = DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 1,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::IsInteger {
                    fail: Label(2),
                    src: Operand::Register(Register::X(0)),
                },
                Instruction::Jump { label: Label(3) },
                Instruction::Return,
                Instruction::Label { n: 2 },
                Instruction::Move {
                    src: Operand::Register(Register::X(0)),
                    dst: Register::X(0),
                },
                Instruction::Jump { label: Label(3) },
                Instruction::Label { n: 3 },
                Instruction::BsMatch {
                    fail: Label(4),
                    ctx: Operand::Register(Register::X(0)),
                    commands: vec![BsMatchCommand::GetTail {
                        live: 1,
                        unit: 1,
                        dst: Register::X(1),
                    }],
                },
                Instruction::Return,
                Instruction::Label { n: 4 },
                Instruction::Return,
            ],
            labels,
        );

        let observed_internal_site = Cell::new(0usize);
        let facts = module
            .analyze_function_with_internal_subsite_analyzer(
                &module.functions[0],
                |module, range, offset, state, function, structural, collector_safety| {
                    if offset == 8 {
                        observed_internal_site.set(observed_internal_site.get() + 1);
                        assert!(matches!(
                            structural.states.get(7),
                            Some(Some(PropagatedState::Complete(_)))
                        ));
                        let site_visit = structural
                            .traversal_order
                            .iter()
                            .position(|local| *local == 8)
                            .expect("internal site was structurally visited");
                        let late_predecessor_visit = structural
                            .traversal_order
                            .iter()
                            .position(|local| *local == 6)
                            .expect("late join predecessor was structurally visited");
                        assert!(site_visit < late_predecessor_visit);
                        assert!(structural.edges_by_source[6].iter().any(|edge| {
                            edge.source == InstructionOffset::new(6)
                                && edge.target == Some(InstructionOffset::new(7))
                                && matches!(edge.kind, ControlFlowEdgeKind::Jump)
                        }));
                    }
                    internal_subsite_facts(
                        module,
                        range,
                        offset,
                        state,
                        function,
                        structural,
                        collector_safety,
                    )
                },
            )
            .expect("compatible join reaches internal-site analysis");
        assert_eq!(observed_internal_site.get(), 1);
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                instruction,
                command: 0,
                ..
            } if *instruction == InstructionOffset::new(8)
        )));

        module.instructions[5] = Instruction::Allocate {
            stack_need: 1,
            live: 1,
        };
        observed_internal_site.set(0);
        let error = module
            .analyze_function_with_internal_subsite_analyzer(
                &module.functions[0],
                |module, range, offset, state, function, structural, collector_safety| {
                    if offset == 8 {
                        observed_internal_site.set(observed_internal_site.get() + 1);
                    }
                    internal_subsite_facts(
                        module,
                        range,
                        offset,
                        state,
                        function,
                        structural,
                        collector_safety,
                    )
                },
            )
            .expect_err("mutated frame join must fail structurally");
        assert!(matches!(
            error,
            AnalysisError::IncompatibleJoin { target }
                if target == InstructionOffset::new(7)
        ));
        assert_eq!(observed_internal_site.get(), 0);
    }

    #[test]
    fn frame_restore_maps_arbitrary_valid_boundaries() {
        for restored_slots in 0..=u16::MAX {
            for source_slots in [0, restored_slots / 2, restored_slots] {
                let mapping = FrameRestore::new(source_slots, restored_slots)
                    .expect("ordered frame sizes form a restore mapping");
                let trimmed_slots = restored_slots - source_slots;

                assert_eq!(mapping.source_slots(), source_slots);
                assert_eq!(mapping.restored_slots(), restored_slots);
                assert_eq!(mapping.trimmed_slots(), trimmed_slots);
                assert_eq!(
                    mapping.source_y(trimmed_slots),
                    (source_slots > 0).then_some(0)
                );
                assert_eq!(mapping.source_y(restored_slots), None);
                if trimmed_slots > 0 {
                    assert_eq!(mapping.source_y(trimmed_slots - 1), None);
                }
                if source_slots > 0 {
                    assert_eq!(mapping.source_y(restored_slots - 1), Some(source_slots - 1));
                }
            }
        }
        assert!(FrameRestore::new(1, 0).is_none());
    }

    #[test]
    fn frame_restore_requires_matching_internal_coordinates() {
        let mapping = frame_restore(
            OpenFrame {
                slots: 2,
                removed: 13,
            },
            OpenFrame {
                slots: 5,
                removed: 10,
            },
        )
        .expect("matching nonzero frame origins map exactly");
        assert_eq!(mapping.source_slots(), 2);
        assert_eq!(mapping.restored_slots(), 5);
        assert_eq!(mapping.source_y(2), None);
        assert_eq!(mapping.source_y(3), Some(0));
        assert_eq!(mapping.source_y(4), Some(1));

        assert!(
            frame_restore(
                OpenFrame {
                    slots: 3,
                    removed: 13,
                },
                OpenFrame {
                    slots: 5,
                    removed: 10,
                },
            )
            .is_err()
        );
        assert!(
            frame_restore(
                OpenFrame {
                    slots: 5,
                    removed: 10,
                },
                OpenFrame {
                    slots: 2,
                    removed: 13,
                },
            )
            .is_err()
        );
        assert!(
            frame_restore(
                OpenFrame {
                    slots: 1,
                    removed: u32::MAX,
                },
                OpenFrame {
                    slots: 1,
                    removed: u32::MAX,
                },
            )
            .is_err()
        );
    }
}

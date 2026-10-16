//! Public semantic vocabulary: identities, sites, facts, effects, and analysis errors.

use std::fmt;
use std::ops::Range;

use erly_symbols::Mfa;
use thiserror::Error;

use crate::{BeamSourceIdentity, DreamModule, FReg, Label, Register, SyntheticModuleGeneration};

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
    pub(super) fn consume(self, size: u64) -> Option<Self> {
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
    pub(super) fn new(source_slots: u16, restored_slots: u16) -> Option<Self> {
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
    pub(super) term_definitions: Box<[Register]>,
    pub(super) float_definitions: Box<[FReg]>,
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
    pub(super) site: InstructionSite,
    pub(super) pre_state: InstructionState,
    pub(super) actions: Box<[ExecutionAction]>,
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
    pub(super) term_uses: Box<[Register]>,
    pub(super) term_definitions: Box<[Register]>,
    pub(super) float_uses: Box<[FReg]>,
    pub(super) float_definitions: Box<[FReg]>,
    pub(super) effects: Box<[SemanticEffect]>,
    pub(super) liveness_inputs: Box<[LivenessInput]>,
    pub(super) internal_subsites: Box<[InstructionSubsiteFacts]>,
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
    pub(super) range: Range<InstructionOffset>,
    pub(super) instructions: Box<[InstructionFacts]>,
    pub(super) edges: Box<[ControlFlowEdge]>,
    pub(super) unresolved_outcomes: Box<[UnresolvedOutcomeProof]>,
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

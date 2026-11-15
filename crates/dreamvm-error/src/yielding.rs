//! Yielding-BIF protocol: continuation steps, root and snapshot vocabulary, and the resume destination and context.

use crate::{CryptoHashNifErrorKind, TrapFuture};

/// One completed slice of a process-owned yielding BIF.
///
/// `reductions` describes continuation-owned work that has already happened
/// in this slice. The interpreter charges it before either yielding again or
/// exposing the final value/exception. Destination operations separately
/// charge their completed build, inventory, and ready-snapshot work; that work
/// must not also appear in this field. Unfinished work is never billed
/// speculatively.
#[doc(hidden)]
pub enum YieldingBifStep {
    /// More CPU work remains; keep the continuation on the process and put the
    /// process back on its run queue.
    Yielded { reductions: u32 },
    /// A logical OTP allowance or a full private physical quantum is exhausted.
    /// Charge the receipt, surrender any remaining physical slot allowance
    /// without another public debit, and keep the same body for ordinary
    /// scheduler reentry. A purely physical quantum may report zero reductions.
    /// Shorter private work slices use `Yielded`.
    /// A consumer without a running scheduling owner must reject this step.
    BudgetExhausted { reductions: u32 },
    /// The native call atomically published its selected return or exception.
    Complete { reductions: u32 },
    /// The selected continuation completed every process-root projection and
    /// transferred plain host sources into one cancellable async trap.
    Trap { future: TrapFuture, reductions: u32 },
    /// Park one display-string worker while the existing yielding holder
    /// retains its original BIF arguments and prepared success atom.
    DisplayStringTrap {
        future: TrapFuture,
        reductions: u32,
        prepared_true: YieldingRootId,
    },
    /// Park one regex worker while its existing holder retains every argument
    /// and result role. Completion restores a bounded builder to that holder.
    RegexTrap { future: TrapFuture, reductions: u32 },
    /// Transfer the selected native invocation to its real BEAM trap helper.
    /// The destination qualifies the closed purpose and original call before
    /// publishing arguments and retiring this yielding holder.
    BeamTailCall {
        request: YieldingBeamTailCall,
        reductions: u32,
    },
}

/// Closed native-to-BEAM trap exports, carrying only original-holder root IDs.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum YieldingBeamTailCall {
    /// `re:run/2,3` transfers to the loaded `re:grun/3` export. Arguments are
    /// the original subject, a live compiled pattern, and OTP's options tuple.
    RegexGlobal { arguments: [YieldingRootId; 3] },
}

/// Opaque identity of one process-resident root retained by a yielding BIF.
///
/// The identity is inert outside the exact resident wrapper that minted it.
/// It carries no execution word, address, heap identity, or projection
/// capability. Slot and wrapper generations prevent stale IDs from naming a
/// later occupant of the same slab slot.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct YieldingRootId {
    wrapper_generation: core::num::NonZeroU64,
    slot_index: usize,
    slot_generation: core::num::NonZeroU64,
}

/// Opaque identity of one process-resident immutable map snapshot.
///
/// The identity is valid only in the resident wrapper that admitted the
/// snapshot. The owning process separately retains its exact map root,
/// physical checkpoint, traversal direction, and output role.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct YieldingMapSnapshotId {
    wrapper_generation: core::num::NonZeroU64,
    slot_index: usize,
    slot_generation: core::num::NonZeroU64,
}

/// Source of one initial root in a newly admitted yielding continuation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingRootSeed {
    /// Retain one argument from the exact native call's argument cohort.
    Argument(usize),
    /// Mint the exact resident owner's inert nil word.
    Nil,
}

/// Admission recipe for one process-owned immutable map snapshot.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingMapSnapshotSeed {
    map_root_index: usize,
    direction: YieldingMapSnapshotDirection,
    role: YieldingMapSnapshotRole,
}

impl YieldingMapSnapshotSeed {
    #[must_use]
    pub const fn new(
        map_root_index: usize,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
    ) -> Self {
        Self {
            map_root_index,
            direction,
            role,
        }
    }

    #[must_use]
    pub const fn map_root_index(self) -> usize {
        self.map_root_index
    }

    #[must_use]
    pub const fn direction(self) -> YieldingMapSnapshotDirection {
        self.direction
    }

    #[must_use]
    pub const fn role(self) -> YieldingMapSnapshotRole {
        self.role
    }
}

/// Scalar/host-owned recipe for admitting one selected yielding BIF.
///
/// Implementations contain no process word, detached term, heap owner, or
/// root capability. The interpreter first resolves every declared seed into
/// an unpublished resident slab, then lends the resulting opaque IDs to the
/// consuming `bind` call. A rejected bind publishes neither slab nor
/// continuation. Recipes are `Send` so the complete stopped resident can move
/// before binding. They do not require `Sync`, own no heap or projection, and
/// bind only to freshly minted IDs under the destination's canonical RunLease.
#[doc(hidden)]
pub trait YieldingBifSeed: Send + 'static {
    /// Exact number of initial roots requested by this recipe.
    fn root_seed_count(&self) -> usize;

    /// Return one root source. Every index below [`Self::root_seed_count`]
    /// must return `Some`; later indices must return `None`.
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed>;

    /// Exact number of immutable map snapshots requested by this recipe.
    fn map_snapshot_seed_count(&self) -> usize {
        0
    }

    /// Return one map snapshot declaration.
    fn map_snapshot_seed(&self, _index: usize) -> Option<YieldingMapSnapshotSeed> {
        None
    }

    /// Consume the recipe after all declared roots have been minted.
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure>;
}

/// Inert custody of an unchanged rootless yielding admission recipe.
///
/// This carrier exposes no seed selection, binding, root ID or resume operation.
/// The complete stopped interpreter restores it only after its original heap
/// has been installed under the destination scheduler's canonical ownership.
#[doc(hidden)]
#[must_use = "yielding admission custody must restore or retire"]
pub struct YieldingBifStartTransfer {
    seed: Box<dyn YieldingBifSeed>,
    trap_arity: Option<u32>,
}

impl YieldingBifStartTransfer {
    /// Recover the original unpublished recipe after complete owner installation.
    /// This mints no root ID or continuation context.
    #[doc(hidden)]
    pub fn restore(self) -> YieldingBifStart {
        YieldingBifStart {
            seed: self.seed,
            trap_arity: self.trap_arity,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

/// Move-only unpublished admission for one selected yielding BIF.
#[doc(hidden)]
#[must_use = "a yielding admission must be installed or retired"]
pub struct YieldingBifStart {
    seed: Box<dyn YieldingBifSeed>,
    trap_arity: Option<u32>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl YieldingBifStart {
    /// Withdraw the exact rootless seed without creating binding authority.
    #[doc(hidden)]
    pub fn into_transfer(self) -> YieldingBifStartTransfer {
        YieldingBifStartTransfer {
            seed: self.seed,
            trap_arity: self.trap_arity,
        }
    }

    /// Wrap one scalar/host-owned admission recipe.
    pub fn new(seed: impl YieldingBifSeed) -> Self {
        Self {
            seed: Box::new(seed),
            trap_arity: None,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Author the arity of this recipe's OTP-private trap export.
    /// The interpreter uses it only after a real nonterminal yielded slice,
    /// preserving the original dispatch row for source and exception roles.
    pub fn with_trap_arity(mut self, arity: u32) -> Self {
        self.trap_arity = Some(arity);
        self
    }

    /// Return the original recipe's scalar trap observation metadata.
    #[must_use]
    pub fn trap_arity(&self) -> Option<u32> {
        self.trap_arity
    }

    /// Exact initial root count, used for fallible slab preparation.
    #[must_use]
    pub fn root_seed_count(&self) -> usize {
        self.seed.root_seed_count()
    }

    /// Borrow one declared initial root source.
    #[must_use]
    pub fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        self.seed.root_seed(index)
    }

    /// Exact immutable map snapshot count, used for fallible preparation.
    #[must_use]
    pub fn map_snapshot_seed_count(&self) -> usize {
        self.seed.map_snapshot_seed_count()
    }

    /// Borrow one declared immutable map snapshot recipe.
    #[must_use]
    pub fn map_snapshot_seed(&self, index: usize) -> Option<YieldingMapSnapshotSeed> {
        self.seed.map_snapshot_seed(index)
    }

    /// Consume the admission after the interpreter minted every root ID.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the recipe rejects the minted
    /// root cohort.
    pub fn bind(
        self,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        self.seed.bind(roots, map_snapshots)
    }
}

impl YieldingRootId {
    /// Mint one root identity from the private resident slab.
    ///
    /// This is not a general constructor. The selected interpreter resident
    /// wrapper is the sole production caller and validates every later use
    /// against the same three coordinates.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_resident_parts(
        wrapper_generation: core::num::NonZeroU64,
        slot_index: usize,
        slot_generation: core::num::NonZeroU64,
    ) -> Self {
        Self {
            wrapper_generation,
            slot_index,
            slot_generation,
        }
    }

    /// Return the coordinates to the private resident slab.
    ///
    /// No semantic consumer may inspect these values. They exist solely to
    /// let the interpreter validate an ID without giving `dreamvm-error` a
    /// dependency on the concrete resident owner.
    #[doc(hidden)]
    #[must_use]
    pub const fn resident_parts(self) -> (core::num::NonZeroU64, usize, core::num::NonZeroU64) {
        (
            self.wrapper_generation,
            self.slot_index,
            self.slot_generation,
        )
    }
}

impl YieldingMapSnapshotId {
    /// Mint one snapshot identity from the private resident wrapper.
    #[doc(hidden)]
    #[must_use]
    pub const fn from_resident_parts(
        wrapper_generation: core::num::NonZeroU64,
        slot_index: usize,
        slot_generation: core::num::NonZeroU64,
    ) -> Self {
        Self {
            wrapper_generation,
            slot_index,
            slot_generation,
        }
    }

    /// Return coordinates for validation by the private resident wrapper.
    #[doc(hidden)]
    #[must_use]
    pub const fn resident_parts(self) -> (core::num::NonZeroU64, usize, core::num::NonZeroU64) {
        (
            self.wrapper_generation,
            self.slot_index,
            self.slot_generation,
        )
    }
}

/// Structural result of classifying one retained root as a list cell.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingListCell {
    /// The root is `[]` and remains unchanged.
    Nil,
    /// The root was a cons. Its slot now contains the tail and `head` names a
    /// newly retained root containing the head.
    Cons { head: YieldingRootId },
    /// The root is neither `[]` nor a cons and remains unchanged.
    Improper,
}

/// BEAM equality relation used by a yielding continuation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingEquality {
    /// Exact equality (`=:=`).
    Exact,
    /// Arithmetic-equivalent equality (`==`).
    Equivalent,
}

/// BEAM semantic relation advanced by one bounded yielding continuation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticPurpose {
    /// Exact equality (`=:=`).
    ExactEquality,
    /// Arithmetic term order used by `<`, `>`, `=<`, and `>=`.
    ArithmeticOrder,
    /// Exact total term order used by `erts_internal:cmp_term/2`.
    TotalOrder,
    /// Canonical DREAM exact-key hash of the retained left operand.
    ExactHash,
    /// Exact map value selected by the retained map and key roots.
    MapValue,
    /// Owner-bound Flat-map merge reuse over the two retained maps.
    FlatMapMerge,
}

/// Progress of one exact map value read into a retained destination root.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapValueStep {
    Pending,
    Missing,
    Found,
}

/// Progress of a bounded Flat-map reuse operation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingFlatMergeStep {
    /// More work remains on the same rooted operands.
    Pending,
    /// The operands cannot use this Flat-map reuse path.
    NotReusable,
    /// The right operand retains the result, including any committed key graft.
    Reused,
}

/// Completed result of one yielding semantic pair operation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticResult {
    Equality(bool),
    Ordering(core::cmp::Ordering),
    /// The canonical exact-key hash from the existing semantic workspace.
    Hash(u64),
}

/// Progress from one bounded yielding semantic pair operation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingSemanticStep {
    Pending {
        reductions: u32,
    },
    Ready {
        result: YieldingSemanticResult,
        reductions: u32,
    },
}

/// OTP portable-hash algorithm advanced by one selected continuation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingPortableHashAlgorithm {
    /// `erlang:phash2/1,2`.
    Hash2,
    /// Legacy `erlang:phash/2`.
    Legacy,
}

/// Progress from one bounded resident portable-hash slice.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingPortableHashStep {
    /// More source work or allocation-only retry remains at the same site.
    /// `work` counts the hash events this slice spent.
    Pending { work: u32 },
    /// The source contains a value family with no OTP portable hash.
    Badarg,
    /// The complete full-width OTP hash is ready after `work` events.
    Ready { hash: u32, work: u32 },
}

/// ETF atom/float tag generation selected by one yielding encode.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum YieldingEtfMinorVersion {
    V0,
    V1,
    #[default]
    V2,
}

/// Scalar options retained by a selected yielding ETF encoder.
///
/// Source values and traversal children remain in the process-owned yielding
/// root slab. This value deliberately carries no term or VM authority.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct YieldingEtfEncodeOptions {
    pub minor_version: YieldingEtfMinorVersion,
    pub compression: Option<u8>,
    pub deterministic: bool,
    pub local: bool,
}

/// Cached ETF cursor measurement carried across young-heap GC retry.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingEtfPremeasure {
    pub input_len: usize,
    pub direct_words: usize,
    pub cold_slots: usize,
    pub physical_words: usize,
    pub bytes_used: usize,
    pub work_charged: usize,
    pub safe: bool,
    pub used: bool,
    pub max_depth: u32,
    pub max_size_bytes: usize,
}

/// Result of the destination's borrowed direct ETF attempt.
#[doc(hidden)]
pub enum YieldingEtfCursorDecode {
    /// Retain the existing selected decoder for this representation.
    Unsupported,
    /// The destination published its ordinary return partition.
    Returned { work_charged: usize },
    /// Input validation rejected before publishing a terminal.
    Badarg,
    /// A permanent representation or quota limit rejected the input.
    SystemLimit,
    /// Retry the original input after ordinary owner-side service.
    Retry(Option<YieldingEtfPremeasure>),
}

/// Scalar options retained by a selected yielding ETF decoder.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingEtfDecodeOptions {
    pub safe: bool,
    pub used: bool,
    pub max_term_depth: u32,
    pub max_term_size: usize,
}

impl Default for YieldingEtfDecodeOptions {
    fn default() -> Self {
        Self {
            safe: false,
            used: false,
            max_term_depth: u32::MAX,
            max_term_size: usize::MAX,
        }
    }
}

/// Qualification of one retained canonical-map pair cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingCanonicalMapOrder {
    /// Source order; the destination sorts exact keys and retains last values.
    SourceOrder,
    /// The producer has boundedly qualified strictly ascending unique exact keys.
    ExactUniqueAscending,
}

/// Canonical identity projection shared by rooted and fenced ETF readers.
#[doc(hidden)]
pub use dreamvm_term::RegionSetEtfEncodeIdentity as YieldingEtfIdentity;

/// Admission policy for one selected ETF atom or export effect.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingEtfAdmission {
    ExistingOnly,
    ActiveOnly,
    Admit,
}

/// Direction through one exact resident map snapshot.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotDirection {
    Forward,
    Reverse,
}

/// Internal traversal order requested by a retained map consumer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotOrder {
    /// Follow the current representation without preparing semantic key order.
    Representation,
    /// Visit keys in the existing exact-key snapshot order.
    ExactKey,
}

/// Exact list element requested from one resident map snapshot step.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotRole {
    Association,
    Key,
    Value,
}

/// Scalar progress from one method-atomic resident map snapshot step.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotStep {
    /// The source-free schedule advanced but no map entry was published yet.
    Pending {
        reductions: usize,
    },
    End,
    Advanced {
        has_more: bool,
    },
}

/// A bounded map snapshot publication with its exact association charge.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingMapSnapshotBatchStep {
    Pending { reductions: usize },
    End,
    Advanced { associations: usize, has_more: bool },
}

/// Destination of one prepared yielding-BIF term build.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingBuildTarget {
    /// Atomically replace one retained root slot.
    Retained(YieldingRootId),
    /// Atomically publish the built term as this BIF's return value.
    Return,
}

/// Typed prepublication rejection from one yielding-resume operation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingResumeFailure {
    /// A stale, foreign, released, or malformed root ID was supplied.
    InvalidRoot,
    /// Root-slot, planner, or heap scratch allocation failed.
    Allocation,
    /// The nonwrapping resident wrapper generation space is exhausted.
    GenerationExhausted,
    /// A selected trace action's immutable program generation was replaced.
    TraceProgramGeneration,
    /// The scheduler's complete resident root inventory was rejected.
    RootInventory,
    /// A semantic projection encountered malformed owner storage.
    Projection,
    /// The requested term graph could not be prepared or installed.
    Build,
    /// A terminal operation was attempted more than once.
    AlreadyTerminal,
    /// The object-safe backend violated a scoped callback law.
    BackendInvariant,
}

/// Detached tracer identity carried into one selected trace publication.
/// No member contains a resident word or borrows the caller heap.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum YieldingTraceDestination {
    Process(dreamvm_term::Pid),
    Port(dreamvm_term::Port),
    Module {
        module: erly_symbols::Atom,
        state: dreamvm_term::OwnedTerm,
    },
}

/// Rootless process identity for an already parsed selected trace action.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum YieldingTraceTarget {
    /// An exact canonical process identifier.
    Process(dreamvm_term::Pid),
    /// An exact canonical Port subject, separate from its service actor.
    Port(dreamvm_term::Port),
    /// A registered process name resolved at the mutation boundary.
    Registered(erly_symbols::Atom),
    /// Existing processes across homes, optionally including future defaults.
    Processes { include_future: bool },
    /// Existing Ports across homes, optionally including future defaults.
    Ports { include_future: bool },
    /// All existing processes and ports across homes, optionally including future defaults.
    All { include_future: bool },
    /// Future processes, optionally requested through the all-domain `new` atom.
    NewProcesses { include_ports: bool },
    /// Future Ports in the canonical session default.
    NewPorts,
    /// Internal process-domain disable operation, including future processes.
    /// The public all-domain mapper must join ports before selecting this path.
    DisableAllProcesses,
    /// Disable all current tracees and future defaults; count canonical Live ports.
    DisableAll,
}

/// Result and flag rules for the existing selected trace mutation transaction.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum YieldingTrace4Purpose {
    /// Ordinary trace/4 returns the exact-process count and checks conflicts.
    Ordinary,
    /// A match body applies both masks and returns a boolean.
    MatchAction {
        /// Flags removed before enabling the request's flags.
        disable: u32,
        /// Exact provider generation of the authoritative match program.
        expected_generation: u64,
        /// Trace2/3 returns whether state changed; one-flag actions return true.
        return_changed: bool,
    },
}

/// One source-free exact-process `erts_internal:trace/4` settlement.
/// The yielding continuation pins the session magic-reference owner until
/// this request has either committed or been retired.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct YieldingTrace4Request {
    /// The validated current consumer selecting flag and terminal semantics.
    pub purpose: YieldingTrace4Purpose,
    pub session_id: u64,
    pub target: YieldingTraceTarget,
    pub enable: bool,
    pub flags: u32,
    /// With `enable=true`, `None` selects the live session's tracer. A
    /// tracer-less session is resolved to the caller PID before this request
    /// is admitted, so no selected association is left without a destination.
    /// With `enable=false` this value is ignored after flag-list validation.
    pub destination: Option<YieldingTraceDestination>,
}

/// Scalar answer from the target owner of one selected trace change.
///
/// An applied answer is emitted only after the session membership and the
/// live process event gate commit together. Other answers describe a refusal
/// before either effect, so the caller can preserve its exact terminal rules.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedTraceChangeOutcome {
    /// The target owner committed the change; `changed` serves match actions.
    Applied {
        /// Whether the session association changed during this transaction.
        changed: bool,
    },
    /// The target no longer has a live process owner.
    TargetGone,
    /// The validated request conflicts with an existing live association.
    Badarg,
    /// The retained session was explicitly destroyed before publication.
    MissingSession,
    /// The match-action provider generation no longer matches its request.
    StaleGeneration,
    /// Destination admission refused storage before any effect.
    Allocation,
    /// The admitted request was canceled or its producer retired unserved.
    Retired,
}

/// Progress of one module tracer's code qualification before flag parsing
/// advances to its state, How, or target validation.
///
/// This answer carries no callback capability. `Qualified` is valid only while
/// the exact yielding wrapper and current option retain the scheduler's
/// admitted cohort. Publication transfers that same cohort to the target.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingTracerModuleQualification {
    /// Preserve the current option and retry its existing admission.
    Pending,
    /// The module does not provide the required current tracer callbacks.
    Rejected,
    /// The scheduler retains the exact module's callback admission cohort.
    Qualified,
}

/// Terminal installed by the scheduler's selected trace settlement.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingTrace4Settlement {
    /// The same retained request awaits target-owner completion.
    Pending,
    Returned,
    Raised,
}

/// Object-safe receiver for one destination-scoped resident binary window.
///
/// The destination may invoke this visitor exactly once when it reports an
/// available window. The byte slice cannot escape the call.
#[doc(hidden)]
pub trait YieldingBinaryWindowVisitor {
    /// Observe one exact resident byte window.
    fn visit(&mut self, bytes: &[u8]);
}

/// Object-safe receiver for two destination-scoped resident binary windows.
///
/// The destination may invoke this visitor exactly once when both windows are
/// available. Neither byte slice can escape the call.
#[doc(hidden)]
pub trait YieldingBinaryWindowPairVisitor {
    /// Observe two exact resident byte windows together.
    fn visit(&mut self, left: &[u8], right: &[u8]);
}

/// Closed source-defined statistics parser failure identity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InetStatsFunctionClauseKind {
    /// The original socket or Stats shape fails the prim_inet guard.
    Argument,
    /// A nonempty name list reaches its exact retained improper tail.
    ImproperTail {
        /// Number of names already validated by the recursive parser.
        encoded_names: usize,
    },
}

/// Closed source-defined option parser failure identity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InetOptionsFunctionClauseKind {
    /// The original options shape fails the prim_inet guard.
    Argument,
    /// The recursive encoder reaches its exact retained improper tail.
    ImproperTail,
}

/// Source-free values in OTP's private `erlang:memory_1/2` record.
///
/// The selected memory query captures these once before it walks a list. An
/// improper tail uses the same snapshot in its failing argument frame; no VM
/// counter or resident term coordinate crosses this protocol.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YieldingMemoryRecord {
    /// Total allocated bytes.
    pub total: u64,
    /// Process memory bytes.
    pub processes: u64,
    /// Used process memory bytes.
    pub processes_used: u64,
    /// Non-process memory bytes.
    pub system: u64,
    /// Atom memory bytes.
    pub atom: u64,
    /// Used atom memory bytes.
    pub atom_used: u64,
    /// Binary memory bytes.
    pub binary: u64,
    /// Code memory bytes.
    pub code: u64,
    /// ETS memory bytes.
    pub ets: u64,
}

/// Scheduler-owned operations for one bounded yielding slice.
///
/// The implementation joins the exact resident root slab, process heap,
/// complete scheduler RootInventory, atom authority, and unpublished result
/// partition. Every mutating method is method-atomic. It either commits all
/// changed roots and policy state or leaves them byte-for-byte unchanged.
#[doc(hidden)]
pub trait YieldingResumeDestination {
    /// Admit the exact trace transaction without installing a BIF terminal.
    /// The destination retains its code permission in this yielding owner.
    fn admit_trace_transaction(
        &mut self,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Qualify the current module option without installing a BIF terminal.
    ///
    /// A qualified answer requires a retained callback cohort for this exact
    /// wrapper and option. It cannot authorize a later module or publication
    /// without transferring that cohort through the selected trace request.
    fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        let _ = module;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Publish a prepared session return and registry insertion under one
    /// retained trace admission. The registry owner calls the return action
    /// once, after reserving its insertion and before its infallible commit.
    #[allow(
        clippy::type_complexity,
        reason = "one purpose-specific scoped publication lends a once-only prepared return action"
    )]
    fn settle_trace_session_create(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        publication: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), YieldingResumeFailure>,
        ) -> Result<(), YieldingResumeFailure>,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (plan, publication);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install the exact count or badarg terminal before publishing selected
    /// trace membership and its derived process flag aggregate.
    fn settle_trace4(
        &mut self,
        request: &YieldingTrace4Request,
    ) -> Result<YieldingTrace4Settlement, YieldingResumeFailure> {
        let _ = request;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Classify a retained list root. A cons result atomically advances the
    /// source slot to its tail and retains its head in a fresh slab slot.
    fn pop_list_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure>;

    /// Drain consecutive `[Small(0..=255) | Tail]` cons cells from `list_root`
    /// into `buf`, advancing `list_root` in place to the first unconsumed tail
    /// (e.g. `Nil`, a nested list/binary cons cell, or an improper/out-of-range tail).
    /// Returns `Ok(0)` by default or when the current head is not a `0..=255` small int.
    fn drain_byte_list_prefix(
        &mut self,
        _list_root: YieldingRootId,
        _buf: &mut [u8],
    ) -> Result<usize, YieldingResumeFailure> {
        Ok(0)
    }

    /// Return the arity of a retained tuple, or `None` for a non-tuple.
    fn tuple_arity(
        &mut self,
        tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure>;

    /// Retain one tuple element in a newly reserved root slot.
    fn retain_tuple_element(
        &mut self,
        tuple: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure>;

    /// Retain a second identity for one currently occupied root slot.
    fn retain_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure>;

    /// Release one retained root. Release never allocates.
    fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure>;

    /// Compare two retained roots using one BEAM equality relation.
    fn roots_equal(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure>;

    /// Compare retained roots synchronously under exact BEAM term order.
    fn roots_total_cmp(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
    ) -> Result<core::cmp::Ordering, YieldingResumeFailure> {
        let _ = (left, right);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Advance one source-free, GC-refreshable semantic comparison.
    fn advance_semantic_pair(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        purpose: YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<YieldingSemanticStep, YieldingResumeFailure> {
        let _ = (left, right, purpose, work_budget);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Read one portable-hash range from an exact retained integer root.
    fn portable_hash_range(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Advance one bounded portable hash over the exact retained source.
    fn advance_portable_hash(
        &mut self,
        source: YieldingRootId,
        algorithm: YieldingPortableHashAlgorithm,
        work_budget: u32,
    ) -> Result<YieldingPortableHashStep, YieldingResumeFailure> {
        let _ = (source, algorithm, work_budget);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Read the current running reduction allowance without projecting a term.
    /// Private scheduling slices do not define a new logical BIF invocation.
    fn reductions_remaining(&self) -> Result<u32, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Run one encode slice under its original heap's immutable reader.
    /// The callback returns whether raw traversal remains after this slice.
    /// The destination joins and updates the existing holder's movement claim
    /// before relinquishing either exclusive owner borrow. The borrowed root
    /// admission callback accepts only a completed output batch: all capacity
    /// admission precedes publication into that same holder's root bank. The
    /// caller clears raw coordinates before returning false.
    fn with_etf_encode_reader(
        &mut self,
        source: YieldingRootId,
        visit: &mut YieldingEtfEncodeReader<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (source, visit);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project the BEAM-visible family of one retained ETF source.
    fn etf_term_class(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained socket message's optional address.
    fn socket_message_address(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        YieldingResumeFailure,
    > {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project at most `max_cells` binary I/O-vector list cells.
    fn socket_message_iov_prefix(
        &mut self,
        root: YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        YieldingResumeFailure,
    > {
        let _ = (root, max_cells);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained socket message's optional control list.
    fn socket_message_controls(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        YieldingResumeFailure,
    > {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one canonical reference, MagicRef, port, or PID identity.
    fn etf_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<YieldingEtfIdentity>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one rootless callable header.
    fn etf_fun_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one captured fun environment value in a fresh slab slot.
    fn retain_etf_fun_environment(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let _ = (root, index);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one rootless native-record header.
    fn etf_native_record_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermNativeRecordHeader>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one native-record value in definition order.
    fn retain_etf_native_record_value_at(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let _ = (root, index);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Return the exact significant bit width of a binary or bitstring.
    fn etf_bitstring_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Whether OTP's iovec encoder references this binary's aligned payload.
    fn etf_iovec_scattered_payload(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<bool>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one validated binary source for an OTP iovec payload element.
    fn etf_iovec_binary_source(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::PreparedResidentBinaryMatchSource>, YieldingResumeFailure>
    {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Copy one bounded, left-aligned bit chunk into a host scalar.
    fn etf_bitstring_chunk(
        &mut self,
        root: YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        let _ = (root, bit_offset, width);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain one inert nil root for a purpose-local resident accumulator.
    fn retain_etf_nil_root(&mut self) -> Result<YieldingRootId, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Clone the canonical VM identity domain used by this resident process.
    fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Resolve one ordered decoder atom effect under scheduler authority.
    fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (atom, admission);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Resolve one ordered decoder export effect under code authority.
    fn resolve_etf_export(
        &mut self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (module, function, arity, admission);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Recover one live same-VM MagicRef payload under identity authority.
    fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, YieldingResumeFailure> {
        let _ = reference;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Publish one ordered MagicRef recovery association under scheduler
    /// authority.
    fn save_etf_magic_reference(
        &mut self,
        reference: &dreamvm_term::Ref,
        payload: &dreamvm_term::MagicPayload,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (reference, payload);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Hash one retained root using BEAM exact term semantics.
    fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure>;

    /// Return the exact byte length of a whole-byte resident binary view.
    fn binary_len(&mut self, root: YieldingRootId) -> Result<Option<usize>, YieldingResumeFailure>;

    /// Attempt one direct decode from byte custody independent of this heap.
    fn try_decode_etf_in_young_cursor(
        &mut self,
        input: &dreamvm_term::RegionSetBinaryInput,
        options: YieldingEtfDecodeOptions,
    ) -> Result<YieldingEtfCursorDecode, YieldingResumeFailure> {
        let _ = (input, options);
        Ok(YieldingEtfCursorDecode::Unsupported)
    }

    /// Attempt one direct decode using an optional prior cursor measurement.
    fn try_decode_etf_in_young_cursor_premeasured(
        &mut self,
        input: &dreamvm_term::RegionSetBinaryInput,
        options: YieldingEtfDecodeOptions,
        premeasured: Option<YieldingEtfPremeasure>,
    ) -> Result<YieldingEtfCursorDecode, YieldingResumeFailure> {
        let _ = premeasured;
        self.try_decode_etf_in_young_cursor(input, options)
    }

    /// Retain immutable aligned bytes independent of the current heap loan.
    /// Unsupported representations leave the original source unchanged.
    fn retain_binary_input(
        &mut self,
        root: YieldingRootId,
        maximum_bytes: usize,
    ) -> Result<Option<dreamvm_term::RegionSetBinaryInput>, YieldingResumeFailure> {
        let _ = (root, maximum_bytes);
        Ok(None)
    }

    /// Atomically prepend one source-relative binary range to a retained list.
    ///
    /// The destination reprojects `subject` from its current resident root,
    /// builds the range with OTP's small-copy or retained-backing rule, and
    /// replaces `parts` only after complete root-inventory admission. Every
    /// refusal leaves both roots and the list unchanged for retry.
    fn prepend_binary_part(
        &mut self,
        subject: YieldingRootId,
        parts: YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (subject, parts, byte_start, byte_len);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically prepend an ordered batch of source-relative binary ranges to
    /// a retained list, in the exact sequential order of `ranges`.
    fn prepend_binary_parts(
        &mut self,
        subject: YieldingRootId,
        parts: YieldingRootId,
        ranges: &[(u64, u64)],
    ) -> Result<(), YieldingResumeFailure> {
        for &(byte_start, byte_len) in ranges {
            self.prepend_binary_part(subject, parts, byte_start, byte_len)?;
        }
        Ok(())
    }

    /// Atomically prepend ordered `{Pos, Len}` 2-tuples to a retained list,
    /// preserving the exact slice order (`pairs[0]` becomes the new head).
    fn prepend_match_pairs(
        &mut self,
        matches: YieldingRootId,
        pairs: &[(u64, u64)],
    ) -> Result<(), YieldingResumeFailure> {
        if pairs.is_empty() {
            return Ok(());
        }
        let plan = crate::build_prepend_match_pairs_plan(pairs)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.install_term_plan(plan, &[matches], YieldingBuildTarget::Retained(matches))
    }

    /// Atomically build and install `{ok, Payload}` directly from owned bytes.
    fn install_return_ok_bytes(
        &mut self,
        bytes: Vec<u8>,
        binary_mode: bool,
        header: u32,
    ) -> Result<(), YieldingResumeFailure> {
        let plan = crate::build_ok_bytes_plan(bytes, binary_mode, header)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.install_term_plan(plan, &[], YieldingBuildTarget::Return)
    }

    /// Copy one exact byte window without exposing resident backing.
    fn copy_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure>;

    /// Lend one exact byte window without exposing resident backing.
    fn visit_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn YieldingBinaryWindowVisitor,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (root, start, len, visitor);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Lend two exact byte windows without exposing resident backing.
    fn visit_binary_window_pair(
        &mut self,
        left: YieldingRootId,
        left_start: usize,
        right: YieldingRootId,
        right_start: usize,
        len: usize,
        visitor: &mut dyn YieldingBinaryWindowPairVisitor,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (left, left_start, right, right_start, len, visitor);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one resident small integer into host scalar state.
    fn small_integer(&mut self, root: YieldingRootId)
    -> Result<Option<i64>, YieldingResumeFailure>;

    /// Project one retained integer or float into host-owned scalar state.
    fn number(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Classify one retained integer by sign and machine-word magnitude
    /// without allocating or copying an arbitrary-precision value.
    fn integer_sign_magnitude(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Copy a bounded little-endian integer magnitude window.
    ///
    /// The returned count is the complete limb count. A rejected projection
    /// leaves the retained root unchanged for the next reduction slice.
    fn copy_integer_limb_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        let _ = (root, start, destination);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained root as a canonical atom identity.
    fn atom_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Inspect the current owner/resource/buffer/read-ahead map roles.
    fn owner_resource_map_fields(
        &mut self,
        root: YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<Option<dreamvm_term::RegionSetOwnerResourceMapFields>, YieldingResumeFailure> {
        let _ = (root, caller, read_number);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Project one retained opaque resource handle into host-owned identity.
    fn resource_ref(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, YieldingResumeFailure> {
        let _ = root;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Detach one ordered retained-root cohort into canonical ownership.
    ///
    /// This operation is method-atomic. Rejection leaves every supplied root
    /// occupied and unchanged. Success releases those exact root slots only
    /// after the immutable cohort exists, so a yielding continuation can hand
    /// a completed semantic recipe to a scheduler purpose holder without
    /// storing a process word or replaying its traversal.
    fn take_owned_roots(
        &mut self,
        roots: &[YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, YieldingResumeFailure> {
        let _ = roots;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically cons one Store-selected snapshot role onto a retained
    /// accumulator. The implementation publishes no owner or resident word.
    fn install_map_snapshot_step(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure>;

    /// Publish at most `limit` associations. A destination without a scalar
    /// batch route retains the exact one-association terminal.
    fn install_map_snapshot_batch(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        limit: usize,
    ) -> Result<YieldingMapSnapshotBatchStep, YieldingResumeFailure> {
        if limit == 0 || limit > 64 {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(
            match self.install_map_snapshot_step(snapshot, accumulator)? {
                YieldingMapSnapshotStep::Pending { reductions } => {
                    YieldingMapSnapshotBatchStep::Pending { reductions }
                }
                YieldingMapSnapshotStep::End => YieldingMapSnapshotBatchStep::End,
                YieldingMapSnapshotStep::Advanced { has_more } => {
                    YieldingMapSnapshotBatchStep::Advanced {
                        associations: 1,
                        has_more,
                    }
                }
            },
        )
    }

    /// Transfer one retained map root into a dynamically opened snapshot.
    fn open_map_snapshot(
        &mut self,
        map: YieldingRootId,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
        order: YieldingMapSnapshotOrder,
    ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
        let _ = (map, direction, role, order);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Select one value from the retained map by the exact retained key.
    /// A pending or missing selection leaves `target` unchanged.
    fn select_map_value(
        &mut self,
        map: YieldingRootId,
        key: YieldingRootId,
        target: YieldingRootId,
    ) -> Result<YieldingMapValueStep, YieldingResumeFailure> {
        let _ = (map, key, target);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Retain the checked key tuple of a Flat map, or report another shape.
    fn retain_flat_map_keys(
        &mut self,
        map: YieldingRootId,
    ) -> Result<Option<YieldingRootId>, YieldingResumeFailure> {
        let _ = map;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Advance the owner-bound Flat-map reuse decision and optional graft.
    fn flat_map_merge_reuse(
        &mut self,
        maps: [YieldingRootId; 2],
    ) -> Result<YieldingFlatMergeStep, YieldingResumeFailure> {
        let _ = maps;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Select one physical union terminal without importing its associations.
    fn select_map_iteration_run(
        &mut self,
        map: YieldingRootId,
        path: [u64; 2],
        reverse: bool,
    ) -> Result<dreamvm_term::PreparedResidentMapIterationSelection, YieldingResumeFailure> {
        let _ = (map, path, reverse);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Transfer one retained map seat into one selected physical-entry snapshot.
    fn open_map_iteration_entry(
        &mut self,
        map: YieldingRootId,
        run: &dreamvm_term::PreparedResidentMapIterationRun,
        member: usize,
    ) -> Result<YieldingMapSnapshotId, YieldingResumeFailure> {
        let _ = (map, run, member);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Build one canonical map from retained key-value roots and replace the
    /// target. Success consumes every pair root; rejection preserves them.
    fn install_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
        order: YieldingCanonicalMapOrder,
        hashes: Option<&[u64]>,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (target, pairs, order, hashes);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install one prepared graph using the supplied local root
    /// cohort as the plan's opaque ExistingRoot namespace.
    fn install_term_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
        target: YieldingBuildTarget,
    ) -> Result<(), YieldingResumeFailure>;

    /// Check and install the same complete plan against the original heap cap.
    ///
    /// `refresh_capacity` starts a new exclusive interval after any ordinary
    /// context operation. False admission records the original capacity request
    /// and leaves roots unchanged. Success advances the original slot budget
    /// only after publication. Unsupported backends reject this operation.
    fn try_install_term_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
        target: YieldingBuildTarget,
        refresh_capacity: bool,
    ) -> Result<bool, YieldingResumeFailure> {
        let _ = (plan, local_roots, target, refresh_capacity);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically import one detached owner as the sole ExistingRoot role in
    /// a final return graph. Refusal publishes neither the owner nor a result.
    fn install_return_owned_term_build(
        &mut self,
        value: dreamvm_term::OwnedTerm,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (value, plan);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Import the complete retained source roles in one final return graph.
    fn install_return_owned_terms_build(
        &mut self,
        values: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (values, plan);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Build a completed result from existing roots followed by borrowed owned roles.
    /// The original continuation keeps every owned source on refusal or unwind.
    fn install_term_plan_with_owned_sources(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        roots: &[YieldingRootId],
        owned: &[dreamvm_term::OwnedTerm],
        target: YieldingBuildTarget,
    ) -> Result<(), YieldingResumeFailure> {
        if !owned.is_empty() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        self.install_term_plan(plan, roots, target)
    }

    /// Atomically publish one retained root as the BIF's return value.
    fn install_return_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure>;

    /// Publish a bounded canonical `%T` byte prefix into the exact retained
    /// match-spec diagnostic owner, without creating another term result.
    fn install_match_spec_diagnostic_bytes(
        &mut self,
        _bytes: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install the canonical `badarg` resident exception.
    fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure>;

    /// Install one canonical `badarg` terminal with EEP-54 `badopt` cause.
    fn install_badopt(&mut self) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install one canonical `error:system_limit` terminal.
    fn install_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install one generic `error:Reason` resident exception.
    fn install_error_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (plan, local_roots);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install one exact hash private-NIF structured error.
    ///
    /// The destination must join the closed scalar kind to the retained
    /// private-NIF identity and original argument roots. No caller-supplied
    /// reason plan or frame metadata is accepted.
    fn install_crypto_hash_nif_error(
        &mut self,
        kind: CryptoHashNifErrorKind,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = kind;
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install the selected classic statistics parser's improper-tail error.
    ///
    /// The destination qualifies the retained `inet:getstat/1,2` origin and
    /// uses the original socket and Stats roles for the argument failure, or
    /// joins `tail` to its resident slab for an improper-list failure. The
    /// closed kind carries no caller-supplied MFA or stack. A refusal preserves
    /// both the exact source roles and parser progress.
    fn install_inet_stats_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetStatsFunctionClauseKind,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (tail, kind);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install a qualified classic options parser failure with its exact tail.
    /// Validated encoder arities contain only source-defined 2 or 3.
    fn install_inet_options_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (tail, kind, encoded_arities);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Install the qualified `erlang:memory_1/2` improper-tail failure.
    ///
    /// The destination joins the retained tail to the closed memory record
    /// and captures the original caller stack. Refusal retains both inputs.
    fn install_memory_function_clause(
        &mut self,
        tail: YieldingRootId,
        record: YieldingMemoryRecord,
    ) -> Result<(), YieldingResumeFailure> {
        let _ = (tail, record);
        Err(YieldingResumeFailure::BackendInvariant)
    }

    /// Atomically install `length/1`'s late improper-list `badarg`.
    ///
    /// The exception retains `original` in the synthetic
    /// `{erlang, length, [Original]}` top frame and installs
    /// `#{module => erl_erts_errors}` as its EEP-54 error information.
    fn install_length_badarg(
        &mut self,
        original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure>;
}

/// Scheduler-observed terminal of one yielding-resume context.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YieldingResumeTerminal {
    /// No return or exception has been published in this slice.
    Active,
    /// A terminal operation was attempted but did not commit.
    Failed,
    /// A normal BIF return was atomically published.
    Returned,
    /// A resident exception was atomically published.
    Raised,
}

/// Nonescaping destination scope for one bounded yielding-BIF slice.
///
/// The context is single-use and thread-bound. It exposes only opaque root
/// IDs and semantic operations. Neither a raw resident word nor a heap/root
/// owner can cross the callback.
#[doc(hidden)]
pub struct YieldingResumeContext<'resume> {
    destination: &'resume mut dyn YieldingResumeDestination,
    terminal: YieldingResumeTerminal,
    consecutive_checked_builds: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl<'resume> YieldingResumeContext<'resume> {
    /// Retain mutation exclusion for this exact trace continuation.
    ///
    /// # Errors
    /// Returns a failure when this context is terminal or admission fails.
    pub fn admit_trace_transaction(
        &mut self,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.admit_trace_transaction()
    }

    /// Qualify one current module tracer option while leaving parsing active.
    ///
    /// The scheduler retains the callback admission; this scalar answer is
    /// neither a reusable module approval nor permission to publish a tracer.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if this context is terminal or its
    /// destination cannot qualify the exact current module option.
    pub fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<YieldingTracerModuleQualification, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.qualify_tracer_module(module)
    }

    /// Publish the prepared session return and canonical registry together.
    ///
    /// # Errors
    /// Refuses a terminal context or unqualified publication before any effect.
    #[allow(
        clippy::type_complexity,
        reason = "the session registry lends its exact once-only publication closure"
    )]
    pub fn settle_trace_session_create(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        publication: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), YieldingResumeFailure>,
        ) -> Result<(), YieldingResumeFailure>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .settle_trace_session_create(plan, publication)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Settle one source-free selected trace request through the scheduler's
    /// process owner and final destination transaction.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the trace request or its final transaction.
    pub fn settle_trace4(
        &mut self,
        request: &YieldingTrace4Request,
    ) -> Result<YieldingTrace4Settlement, YieldingResumeFailure> {
        self.require_active()?;
        match self.destination.settle_trace4(request) {
            Ok(YieldingTrace4Settlement::Pending) => Ok(YieldingTrace4Settlement::Pending),
            Ok(YieldingTrace4Settlement::Returned) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(YieldingTrace4Settlement::Returned)
            }
            Ok(YieldingTrace4Settlement::Raised) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(YieldingTrace4Settlement::Raised)
            }
            Err(error) => Err(error),
        }
    }

    /// Bind the scheduler's exact resident destination for one slice.
    #[must_use]
    pub fn new(destination: &'resume mut dyn YieldingResumeDestination) -> Self {
        Self {
            destination,
            terminal: YieldingResumeTerminal::Active,
            consecutive_checked_builds: false,
            _thread_bound: core::marker::PhantomData,
        }
    }

    fn require_active(&mut self) -> Result<(), YieldingResumeFailure> {
        // An ordinary operation may allocate or materialize a source. Only
        // consecutive checked publications can reuse the previous occupancy.
        self.consecutive_checked_builds = false;
        self.check_active()
    }

    fn check_active(&self) -> Result<(), YieldingResumeFailure> {
        if self.terminal == YieldingResumeTerminal::Active {
            Ok(())
        } else {
            Err(YieldingResumeFailure::AlreadyTerminal)
        }
    }

    /// Consume the context and expose its scheduler terminal latch.
    #[must_use]
    pub fn into_terminal(self) -> YieldingResumeTerminal {
        self.terminal
    }

    /// Classify and, for a cons, advance one retained list cursor.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root operation.
    pub fn pop_list_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.pop_list_root(source)
    }

    /// Drain consecutive `[Small(0..=255) | Tail]` cons cells from `list_root`
    /// into `buf`, advancing `list_root` in place to the first unconsumed tail.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root operation.
    pub fn drain_byte_list_prefix(
        &mut self,
        list_root: YieldingRootId,
        buf: &mut [u8],
    ) -> Result<usize, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.drain_byte_list_prefix(list_root, buf)
    }

    /// Return the arity of one retained tuple.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root operation.
    pub fn tuple_arity(
        &mut self,
        tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.tuple_arity(tuple)
    }

    /// Retain one tuple element in a fresh resident root slot.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot retain the requested element.
    pub fn retain_tuple_element(
        &mut self,
        tuple: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_tuple_element(tuple, index)
    }

    /// Retain another root slot containing the same resident value.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot retain the requested root.
    pub fn retain_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_root(source)
    }

    /// Release one retained root slot without allocation.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root identity.
    pub fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.release_root(root)
    }

    /// Compare two retained roots using one BEAM equality relation.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot compare the supplied roots.
    pub fn roots_equal(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.roots_equal(left, right, relation)
    }

    /// Compare retained roots synchronously under exact BEAM term order.
    ///
    /// Comparison completes inside the current immutable owner borrow. It may
    /// reserve local scratch, but retains no comparison state or child roots
    /// and reports no traversal reduction charge.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, either
    /// root is invalid, scratch allocation fails, or the destination cannot
    /// provide the comparison.
    pub fn roots_total_cmp(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
    ) -> Result<core::cmp::Ordering, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.roots_total_cmp(left, right)
    }

    /// Advance one bounded semantic comparison over two retained roots.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained roots or requested semantic operation.
    pub fn advance_semantic_pair(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        purpose: YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<YieldingSemanticStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .advance_semantic_pair(left, right, purpose, work_budget)
    }

    /// Read a positive portable-hash range from one retained integer root.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained roots or requested semantic operation.
    pub fn portable_hash_range(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.portable_hash_range(root)
    }

    /// Advance one bounded portable hash over the exact retained source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained roots or requested semantic operation.
    pub fn advance_portable_hash(
        &mut self,
        source: YieldingRootId,
        algorithm: YieldingPortableHashAlgorithm,
        work_budget: u32,
    ) -> Result<YieldingPortableHashStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .advance_portable_hash(source, algorithm, work_budget)
    }

    /// Read the current running reduction allowance without projecting a source.
    ///
    /// A continuation that splits one logical invocation into private slices
    /// must retain its allowance across those slices. Scheduler refills do not
    /// authorize a fresh logical budget.
    ///
    /// # Errors
    /// Rejects a terminal context or a destination without this owner boundary.
    pub fn reductions_remaining(&self) -> Result<u32, YieldingResumeFailure> {
        self.check_active()?;
        self.destination.reductions_remaining()
    }

    /// Walk encoding under one qualified immutable loan and the actual call
    /// budget. No borrow survives this callback. Returning `true` retains raw
    /// traversal and arms the exact original holder's heap fence.
    ///
    /// # Errors
    /// Rejects terminal contexts, foreign claims and invalid source roots.
    pub fn with_etf_encode_reader(
        &mut self,
        source: YieldingRootId,
        visit: &mut YieldingEtfEncodeReader<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.with_etf_encode_reader(source, visit)
    }

    /// Read the lexical class of one retained ETF source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn etf_term_class(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_term_class(root)
    }

    /// Project one retained socket message's optional address.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn socket_message_address(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        YieldingResumeFailure,
    > {
        self.require_active()?;
        self.destination.socket_message_address(root)
    }

    /// Project a bounded binary I/O-vector prefix from one retained message.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn socket_message_iov_prefix(
        &mut self,
        root: YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        YieldingResumeFailure,
    > {
        self.require_active()?;
        self.destination.socket_message_iov_prefix(root, max_cells)
    }

    /// Project one retained socket message's optional control list.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained source projection.
    pub fn socket_message_controls(
        &mut self,
        root: YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        YieldingResumeFailure,
    > {
        self.require_active()?;
        self.destination.socket_message_controls(root)
    }

    /// Read an ETF source identity when its class carries one.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained identity projection.
    pub fn etf_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<YieldingEtfIdentity>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_identity(root)
    }

    /// Read the header of one retained fun source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained fun-header projection.
    pub fn etf_fun_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_fun_header(root)
    }

    /// Retain one fun environment value by index.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the fun root, environment index, or root retention.
    pub fn retain_etf_fun_environment(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_fun_environment(root, index)
    }

    /// Read one retained native record header.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained native record projection.
    pub fn etf_native_record_header(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermNativeRecordHeader>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_native_record_header(root)
    }

    /// Retain one native record value at its definition-order ordinal.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the native record root, requested ordinal, or root retention.
    pub fn retain_etf_native_record_value_at(
        &mut self,
        root: YieldingRootId,
        index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .retain_etf_native_record_value_at(root, index)
    }

    /// Read the bit length of one retained bitstring source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained bitstring projection.
    pub fn etf_bitstring_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_bitstring_len(root)
    }

    /// Observe whether an ETF source has a scattered payload.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained iovec payload projection.
    pub fn etf_iovec_scattered_payload(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<bool>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_iovec_scattered_payload(root)
    }

    /// Read the prepared binary source for ETF iovec construction.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained binary source preparation.
    pub fn etf_iovec_binary_source(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::PreparedResidentBinaryMatchSource>, YieldingResumeFailure>
    {
        self.require_active()?;
        self.destination.etf_iovec_binary_source(root)
    }

    /// Read one bounded bitstring chunk for ETF encoding.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the retained bitstring or requested chunk.
    pub fn etf_bitstring_chunk(
        &mut self,
        root: YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .etf_bitstring_chunk(root, bit_offset, width)
    }

    /// Retain a nil root for ETF construction.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects nil-root retention.
    pub fn retain_etf_nil_root(&mut self) -> Result<YieldingRootId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_etf_nil_root()
    }

    /// Read the destination VM identity domain for ETF processing.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the VM identity-domain query.
    pub fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.etf_identity_domain()
    }

    /// Resolve an atom through the selected ETF admission policy.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atom resolution under the requested admission policy.
    pub fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.resolve_etf_atom(atom, admission)
    }

    /// Resolve an export through the selected ETF admission policy.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects export resolution under the requested admission policy.
    pub fn resolve_etf_export(
        &mut self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
        admission: YieldingEtfAdmission,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .resolve_etf_export(module, function, arity, admission)
    }

    /// Recover the retained payload of a magic reference when available.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects magic-reference payload recovery.
    pub fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.recover_etf_magic(reference)
    }

    /// Publish one ordered MagicRef recovery association through the runtime
    /// identity authority.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects publication of the magic-reference recovery association.
    pub fn save_etf_magic_reference(
        &mut self,
        reference: &dreamvm_term::Ref,
        payload: &dreamvm_term::MagicPayload,
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .save_etf_magic_reference(reference, payload)
    }

    /// Hash one retained root using BEAM exact term semantics.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot hash the supplied root.
    pub fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.root_hash(root)
    }

    /// Return the byte length of one retained whole-byte binary view.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn binary_len(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.binary_len(root)
    }

    /// Decode a borrowed immutable byte carrier under this exact destination.
    /// Only an actual returned result commits this context's terminal latch.
    /// # Errors
    /// Rejects a terminal context or destination protocol failure.
    pub fn try_decode_etf_in_young_cursor(
        &mut self,
        input: &dreamvm_term::RegionSetBinaryInput,
        options: YieldingEtfDecodeOptions,
    ) -> Result<YieldingEtfCursorDecode, YieldingResumeFailure> {
        self.try_decode_etf_in_young_cursor_premeasured(input, options, None)
    }

    /// Decode a borrowed immutable byte carrier, reusing a prior cursor
    /// measurement when options and budgets still admit it.
    /// # Errors
    /// Rejects a terminal context or destination protocol failure.
    pub fn try_decode_etf_in_young_cursor_premeasured(
        &mut self,
        input: &dreamvm_term::RegionSetBinaryInput,
        options: YieldingEtfDecodeOptions,
        premeasured: Option<YieldingEtfPremeasure>,
    ) -> Result<YieldingEtfCursorDecode, YieldingResumeFailure> {
        self.require_active()?;
        let result = self
            .destination
            .try_decode_etf_in_young_cursor_premeasured(input, options, premeasured)?;
        if matches!(result, YieldingEtfCursorDecode::Returned { .. }) {
            self.terminal = YieldingResumeTerminal::Returned;
        }
        Ok(result)
    }

    /// Retain byte input without a resident borrow or a payload-sized copy.
    ///
    /// # Errors
    /// Rejects a terminal context, invalid root or malformed backing.
    pub fn retain_binary_input(
        &mut self,
        root: YieldingRootId,
        maximum_bytes: usize,
    ) -> Result<Option<dreamvm_term::RegionSetBinaryInput>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_binary_input(root, maximum_bytes)
    }

    /// Prepend one exact subject range to a private retained list root.
    ///
    /// The range is expressed only as byte offsets. The destination retains
    /// or copies its backing according to the selected binary owner and
    /// commits the cons and list-root replacement together. A rejection does
    /// not consume either root or change this context's terminal state, so
    /// the continuation may retry the same part.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] for an unavailable or invalid root,
    /// range, build, or destination transaction.
    pub fn prepend_binary_part(
        &mut self,
        subject: YieldingRootId,
        parts: YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .prepend_binary_part(subject, parts, byte_start, byte_len)
    }

    /// Prepend an ordered slice of subject byte ranges to a retained list root
    /// in a single atomic transaction when supported by the destination.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] for an unavailable or invalid root,
    /// range, build, or destination transaction, leaving `parts` unchanged.
    pub fn prepend_binary_parts(
        &mut self,
        subject: YieldingRootId,
        parts: YieldingRootId,
        ranges: &[(u64, u64)],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .prepend_binary_parts(subject, parts, ranges)
    }

    /// Prepend ordered `{Pos, Len}` 2-tuples to a retained list root in a
    /// single atomic transaction, preserving `pairs` order (`pairs[0]` first).
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// list root is invalid, or the destination refuses installation.
    pub fn prepend_match_pairs(
        &mut self,
        matches: YieldingRootId,
        pairs: &[(u64, u64)],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.prepend_match_pairs(matches, pairs)
    }

    /// Copy one exact retained binary byte window into host-owned scratch.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection. The destination buffer remains
    /// unchanged when the requested window is not available.
    pub fn copy_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .copy_binary_window(root, start, destination)
    }

    /// Lend one exact resident binary byte window for this callback.
    ///
    /// The callback runs exactly once when the window is available and does
    /// not run for an unavailable window. A backend that violates either law
    /// is rejected as [`YieldingResumeFailure::BackendInvariant`].
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// destination rejects the root projection, or the destination violates
    /// the callback protocol.
    pub fn with_binary_window<R>(
        &mut self,
        root: YieldingRootId,
        start: usize,
        len: usize,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, YieldingResumeFailure> {
        self.require_active()?;

        struct Bridge<F, R> {
            read: Option<F>,
            result: Option<R>,
            repeated: bool,
        }

        impl<F, R> YieldingBinaryWindowVisitor for Bridge<F, R>
        where
            F: for<'bytes> FnOnce(&'bytes [u8]) -> R,
        {
            fn visit(&mut self, bytes: &[u8]) {
                let Some(read) = self.read.take() else {
                    self.repeated = true;
                    return;
                };
                self.result = Some(read(bytes));
            }
        }

        let mut bridge = Bridge {
            read: Some(read),
            result: None,
            repeated: false,
        };
        let available = self
            .destination
            .visit_binary_window(root, start, len, &mut bridge);
        match available {
            Ok(available) if !bridge.repeated && available == bridge.result.is_some() => {
                Ok(bridge.result)
            }
            Ok(_) => Err(YieldingResumeFailure::BackendInvariant),
            Err(error) if bridge.result.is_none() && !bridge.repeated => Err(error),
            Err(_) => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    /// Lend two exact resident binary windows for one callback.
    ///
    /// The callback runs exactly once when both windows are available and does
    /// not run when either is unavailable. A backend that violates either law
    /// is rejected as [`YieldingResumeFailure::BackendInvariant`]. The two
    /// roots may be the same.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// destination rejects either root projection, or the destination violates
    /// the callback protocol.
    pub fn with_binary_window_pair<R>(
        &mut self,
        left: YieldingRootId,
        left_start: usize,
        right: YieldingRootId,
        right_start: usize,
        len: usize,
        read: impl for<'bytes> FnOnce(&'bytes [u8], &'bytes [u8]) -> R,
    ) -> Result<Option<R>, YieldingResumeFailure> {
        self.require_active()?;

        struct Bridge<F, R> {
            read: Option<F>,
            result: Option<R>,
            repeated: bool,
        }

        impl<F, R> YieldingBinaryWindowPairVisitor for Bridge<F, R>
        where
            F: for<'bytes> FnOnce(&'bytes [u8], &'bytes [u8]) -> R,
        {
            fn visit(&mut self, left: &[u8], right: &[u8]) {
                let Some(read) = self.read.take() else {
                    self.repeated = true;
                    return;
                };
                self.result = Some(read(left, right));
            }
        }

        let mut bridge = Bridge {
            read: Some(read),
            result: None,
            repeated: false,
        };
        let available = self.destination.visit_binary_window_pair(
            left,
            left_start,
            right,
            right_start,
            len,
            &mut bridge,
        );
        match available {
            Ok(available) if !bridge.repeated && available == bridge.result.is_some() => {
                Ok(bridge.result)
            }
            Ok(_) => Err(YieldingResumeFailure::BackendInvariant),
            Err(error) if bridge.result.is_none() && !bridge.repeated => Err(error),
            Err(_) => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    /// Project one retained small integer into host scalar state.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn small_integer(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<i64>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.small_integer(root)
    }

    /// Project one retained integer or float into host-owned scalar state.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn number(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.number(root)
    }

    /// Classify one retained integer without allocating an owned bignum.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection. A rejection leaves the root
    /// and context unchanged.
    pub fn integer_sign_magnitude(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.integer_sign_magnitude(root)
    }

    /// Copy one bounded integer magnitude window without detaching the root.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection while keeping the root and context
    /// active for exact retry.
    pub fn copy_integer_limb_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .copy_integer_limb_window(root, start, destination)
    }

    /// Project one retained root as a canonical atom identity.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the root projection.
    pub fn atom_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.atom_identity(root)
    }

    /// Inspect native descriptor Data through its current retained map root.
    ///
    /// # Errors
    /// Returns a destination refusal without withdrawing the original root.
    pub fn owner_resource_map_fields(
        &mut self,
        root: YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<Option<dreamvm_term::RegionSetOwnerResourceMapFields>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .owner_resource_map_fields(root, caller, read_number)
    }

    /// Project one retained opaque resource handle.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the owner-joined resource projection.
    pub fn resource_ref(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.resource_ref(root)
    }

    /// Consume an ordered retained-root cohort into canonical owned roles.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] without releasing any root when the
    /// destination cannot detach the complete cohort.
    pub fn take_owned_roots(
        &mut self,
        roots: &[YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.take_owned_roots(roots)
    }

    /// Advance one exact resident map snapshot and directly update the
    /// retained accumulator with the requested result role.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the snapshot or accumulator identity.
    pub fn advance_map_snapshot(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .install_map_snapshot_step(snapshot, accumulator)
    }

    /// Advance a bounded scalar prefix or the destination's ordinary single
    /// entry path, preserving the exact committed association count.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects the snapshot, accumulator, or bounded advance.
    pub fn advance_map_snapshot_batch(
        &mut self,
        snapshot: YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        limit: usize,
    ) -> Result<YieldingMapSnapshotBatchStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .install_map_snapshot_batch(snapshot, accumulator, limit)
    }

    /// Transfer one retained map root into a dynamically opened snapshot.
    ///
    /// `Ok(None)` means the root is not a map. On `Ok(Some(_))`, the snapshot
    /// owns the root until its terminal advance or resident retirement.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// root is stale, or the destination cannot reserve snapshot state.
    pub fn open_map_snapshot(
        &mut self,
        map: YieldingRootId,
        direction: YieldingMapSnapshotDirection,
        role: YieldingMapSnapshotRole,
        order: YieldingMapSnapshotOrder,
    ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .open_map_snapshot(map, direction, role, order)
    }

    /// Select one exact map value without changing the original key root.
    ///
    /// # Errors
    /// Returns a destination refusal without publishing into `target`.
    pub fn select_map_value(
        &mut self,
        map: YieldingRootId,
        key: YieldingRootId,
        target: YieldingRootId,
    ) -> Result<YieldingMapValueStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.select_map_value(map, key, target)
    }

    /// Retain the original key tuple when the rooted map is Flat.
    ///
    /// # Errors
    /// Returns a refusal without changing the map root.
    pub fn retain_flat_map_keys(
        &mut self,
        map: YieldingRootId,
    ) -> Result<Option<YieldingRootId>, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.retain_flat_map_keys(map)
    }

    /// Advance a bounded Flat-map reuse decision over the original map roots.
    ///
    /// # Errors
    /// Returns a refusal before publishing any graft.
    pub fn flat_map_merge_reuse(
        &mut self,
        maps: [YieldingRootId; 2],
    ) -> Result<YieldingFlatMergeStep, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.flat_map_merge_reuse(maps)
    }

    /// Select one physical terminal of the retained map.
    ///
    /// The result distinguishes Flat storage, an invalid packed path and one
    /// checked run. No association has been imported or consumed.
    ///
    /// # Errors
    ///
    /// Returns an error if the context, map root, or projection is unavailable.
    pub fn select_map_iteration_run(
        &mut self,
        map: YieldingRootId,
        path: [u64; 2],
        reverse: bool,
    ) -> Result<dreamvm_term::PreparedResidentMapIterationSelection, YieldingResumeFailure> {
        self.require_active()?;
        self.destination
            .select_map_iteration_run(map, path, reverse)
    }

    /// Transfer a retained map seat into one selected association snapshot.
    ///
    /// The ordinary snapshot transaction owns imports, collection refresh and
    /// retirement. An unsuccessful open leaves the seat with the caller.
    ///
    /// # Errors
    ///
    /// Returns an error if the selection is stale or snapshot storage refuses.
    pub fn open_map_iteration_entry(
        &mut self,
        map: YieldingRootId,
        run: &dreamvm_term::PreparedResidentMapIterationRun,
        member: usize,
    ) -> Result<YieldingMapSnapshotId, YieldingResumeFailure> {
        self.require_active()?;
        self.destination.open_map_iteration_entry(map, run, member)
    }

    /// Replace one retained target with a canonical map.
    ///
    /// Success consumes every pair root. Rejection leaves the target and the
    /// complete ordered pair cohort unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination cannot complete the canonical map transaction.
    pub fn replace_root_with_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.install_canonical_map(
            target,
            pairs,
            YieldingCanonicalMapOrder::SourceOrder,
            None,
        )
    }

    /// Install producer-qualified strictly ascending unique exact keys.
    ///
    /// The producer retains qualification across retries. Success consumes
    /// every pair seat; refusal retains the cohort and target unchanged.
    /// Maps above 32 pairs require an exact hash for each key in pair order;
    /// small maps use an empty hash slice.
    ///
    /// # Errors
    /// Returns [`YieldingResumeFailure`] for a rejected destination transaction.
    pub fn replace_root_with_ordered_canonical_map(
        &mut self,
        target: YieldingRootId,
        pairs: &[(YieldingRootId, YieldingRootId)],
        hashes: &[u64],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.destination.install_canonical_map(
            target,
            pairs,
            YieldingCanonicalMapOrder::ExactUniqueAscending,
            Some(hashes),
        )
    }

    /// Prepare and install one graph into a retained root slot.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// graph build fails, or the destination rejects the atomic install.
    pub fn replace_root(
        &mut self,
        target: YieldingRootId,
        local_roots: &[YieldingRootId],
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.destination
            .install_term_plan(plan, local_roots, YieldingBuildTarget::Retained(target))
    }

    /// Check capacity and atomically replace a root with this exact plan.
    ///
    /// `Ok(false)` leaves the root unchanged and requests an ordinary yield for
    /// collection. The caller must also retain its unexecuted scalar cursor and
    /// debit. Only consecutive successful checked builds reuse slot occupancy;
    /// every ordinary context operation ends that interval.
    ///
    /// # Errors
    /// Returns a failure when the context is terminal, the plan has no complete
    /// heap quantity, or the destination rejects its original installation.
    pub fn try_replace_root_with_plan(
        &mut self,
        target: YieldingRootId,
        local_roots: &[YieldingRootId],
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<bool, YieldingResumeFailure> {
        self.check_active()?;
        let refresh_capacity = !self.consecutive_checked_builds;
        self.consecutive_checked_builds = false;
        let installed = self.destination.try_install_term_plan(
            plan,
            local_roots,
            YieldingBuildTarget::Retained(target),
            refresh_capacity,
        )?;
        self.consecutive_checked_builds = installed;
        Ok(installed)
    }

    /// Project one binary window and atomically replace a retained root with
    /// a graph prepared from its borrowed bytes.
    ///
    /// The build callback runs inside the lexical byte loan and produces only
    /// an owned semantic plan. The loan ends before the destination receives
    /// that plan through the existing retained-root installation transaction.
    /// `Ok(false)` means the requested window was unavailable and the callback
    /// did not run.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// destination rejects the source projection, the graph build fails, or
    /// the destination rejects the atomic retained-root installation. Every
    /// rejection leaves the target root unchanged.
    pub fn replace_root_from_binary_window(
        &mut self,
        source: YieldingRootId,
        start: usize,
        len: usize,
        target: YieldingRootId,
        local_roots: &[YieldingRootId],
        build: impl for<'bytes, 'build> FnOnce(
            &'bytes [u8],
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        )
            -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<bool, YieldingResumeFailure> {
        let local_root_count = local_roots.len();
        let plan = self.with_binary_window(source, start, len, move |bytes| {
            dreamvm_term::PreparedTermBuildPlan::build(local_root_count, move |builder, roots| {
                build(bytes, builder, roots)
            })
        })?;
        let Some(plan) = plan else {
            return Ok(false);
        };
        let plan = plan.map_err(|_| YieldingResumeFailure::Build)?;
        self.destination.install_term_plan(
            plan,
            local_roots,
            YieldingBuildTarget::Retained(target),
        )?;
        Ok(true)
    }

    /// Prepare and atomically publish one graph as the final BIF result.
    /// A rejected plan or destination install leaves the context active so
    /// the continuation can retry the same retained source.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// graph build fails, or the destination rejects the atomic publication.
    pub fn return_term(
        &mut self,
        local_roots: &[YieldingRootId],
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_term_plan(plan, local_roots, YieldingBuildTarget::Return)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically build and publish `{ok, Payload}` directly from owned bytes.
    /// A rejected destination install leaves the context active for retry.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination refuses the direct build or fallback plan.
    pub fn return_ok_bytes(
        &mut self,
        bytes: Vec<u8>,
        binary_mode: bool,
        header: u32,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_return_ok_bytes(bytes, binary_mode, header)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically import one detached owner into a final return envelope.
    /// The builder sees that owner as ExistingRoot ordinal zero. A rejected
    /// plan or destination leaves this context active; callers that may retry
    /// must retain their source and supply a fresh cheap owner clone.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal, the builder
    /// rejects the plan, or the destination rejects its atomic installation.
    pub fn return_owned_term_build(
        &mut self,
        value: dreamvm_term::OwnedTerm,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(1, build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_return_owned_term_build(value, plan)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Build one result around immutable source roles retained by this call.
    /// A refusal leaves the context active and publishes no source role.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal, the builder
    /// rejects the plan, or the destination rejects its atomic installation.
    pub fn return_owned_terms_build(
        &mut self,
        values: Vec<dreamvm_term::OwnedTerm>,
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(values.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_return_owned_terms_build(values, plan)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically publish one already prepared destination-local build plan.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atomic publication.
    pub fn return_prepared_term_plan(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), YieldingResumeFailure> {
        self.return_prepared_term_plan_with_sources(plan, &[], &[])
    }

    /// Return a prepared result using existing roots followed by owned roles.
    /// Sources remain borrowed from the original continuation through refusal.
    ///
    /// # Errors
    /// Rejects an inactive context, source qualification or atomic installation.
    #[doc(hidden)]
    pub fn return_prepared_term_plan_with_sources(
        &mut self,
        plan: dreamvm_term::PreparedTermBuildPlan,
        roots: &[YieldingRootId],
        owned: &[dreamvm_term::OwnedTerm],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_term_plan_with_owned_sources(
            plan,
            roots,
            owned,
            YieldingBuildTarget::Return,
        ) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Publish the canonical match-spec diagnostic byte prefix and mark this
    /// yielding slice terminal only after its exact process owner accepts it.
    ///
    /// # Errors
    /// A refused publication leaves the continuation active for exact retry.
    pub fn return_match_spec_diagnostic_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_match_spec_diagnostic_bytes(bytes) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically publish one retained root as the final BIF result.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic publication.
    pub fn return_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_return_root(root) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Returned;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise the canonical `badarg` exception.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic exception publication.
    pub fn raise_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_badarg() {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise `badarg` with the canonical EEP-54 `badopt` cause.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atomic publication.
    pub fn raise_badopt(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_badopt() {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise `system_limit` from the current yielding BIF.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] if the context is terminal or the
    /// destination rejects atomic publication.
    pub fn raise_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_system_limit() {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise one generic `error:Reason` built from retained roots.
    /// A rejected build or destination publication leaves the context active
    /// so a continuation can retry the same retained reason.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal, the
    /// reason plan cannot be built, or exception publication is rejected.
    pub fn raise_error(
        &mut self,
        local_roots: &[YieldingRootId],
        build: impl for<'build> FnOnce(
            &mut dreamvm_term::TermBuilder<'build>,
            dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(local_roots.len(), build)
            .map_err(|_| YieldingResumeFailure::Build)?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_error_plan(plan, local_roots) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise one exact streaming-hash private-NIF failure.
    ///
    /// A rejected destination attempt restores this context to active so the
    /// same scalar kind and retained origin roots can be retried without
    /// replaying native hash work.
    ///
    /// # Errors
    ///
    /// Returns the destination's typed prepublication rejection. The context
    /// remains active so allocation, build, and root-inventory failures can
    /// retry the same request.
    pub fn raise_crypto_hash_nif_error(
        &mut self,
        kind: CryptoHashNifErrorKind,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_crypto_hash_nif_error(kind) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Raise the classic statistics parser's exact improper-tail exception.
    ///
    /// The destination captures the bounded canonical caller stack and adds
    /// only the source-defined `prim_inet` parser frames. No frame identity or
    /// raw execution word is accepted from the producer.
    ///
    /// # Errors
    ///
    /// Returns the typed destination rejection and restores this context to
    /// active so the same tail and validated-name count can be retried.
    pub fn raise_inet_stats_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetStatsFunctionClauseKind,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_inet_stats_function_clause(tail, kind)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Raise the retained options parser failure without accepting a stack
    /// or MFA from the producer. The destination qualifies inet:getopts/2.
    ///
    /// # Errors
    /// Returns the typed destination refusal with this context active for retry.
    pub fn raise_inet_options_function_clause(
        &mut self,
        tail: YieldingRootId,
        kind: InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_inet_options_function_clause(tail, kind, encoded_arities)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Raise the private `erlang:memory_1/2` improper-tail exception.
    ///
    /// A destination refusal leaves the continuation active with the same
    /// retained tail and source-free snapshot for an exact retry.
    ///
    /// # Errors
    ///
    /// Returns the typed destination refusal without publishing an exception.
    pub fn raise_memory_function_clause(
        &mut self,
        tail: YieldingRootId,
        record: YieldingMemoryRecord,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self
            .destination
            .install_memory_function_clause(tail, record)
        {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }

    /// Atomically raise `length/1`'s late improper-list `badarg` while
    /// preserving the exact original argument in its synthetic top frame.
    ///
    /// # Errors
    ///
    /// Returns [`YieldingResumeFailure`] when the context is terminal or the
    /// destination rejects the atomic exception publication.
    pub fn raise_length_badarg(
        &mut self,
        original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        self.require_active()?;
        self.terminal = YieldingResumeTerminal::Failed;
        match self.destination.install_length_badarg(original) {
            Ok(()) => {
                self.terminal = YieldingResumeTerminal::Raised;
                Ok(())
            }
            Err(error) => {
                self.terminal = YieldingResumeTerminal::Active;
                Err(error)
            }
        }
    }
}

/// Typed state machine for native CPU work that must cooperate with BEAM
/// scheduling.
///
/// Under the selected resident boundary, implementations retain only scalar
/// state, host buffers, and opaque [`YieldingRootId`] values. The process-owned
/// wrapper owns every execution word and reports occupied slab slots to the
/// complete scheduler RootInventory.
/// This protocol is deliberately separate from async traps: resuming it never
/// waits for external readiness and must perform a bounded amount of CPU work.
/// Implementations are `Send` and own no resident roots, heap capability, or
/// retained projection. Opaque root IDs continue to name the process-owned
/// slab; moving this state does not authorize access to that slab. After a
/// complete resident transfer, the destination scheduler supplies a fresh
/// context under its canonical RunLease. The context and its lexical views
/// cannot cross that owner boundary. Shared concurrent access is not required.
#[doc(hidden)]
pub trait YieldingBifContinuation: Send + 'static {
    /// Whether this consumer owns exact OTP encode work accounting.
    ///
    /// Its bounded host retention and owned-output retries carry zero debit.
    /// The scheduler must not add its generic unchanged-budget anti-spin cost.
    fn uses_otp_encode_accounting(&self) -> bool {
        false
    }

    /// Retire inert encode coordinates before the joined heap fence releases.
    ///
    /// Owning output and backing resources stay in this original body until
    /// its scheduler-owned post-lease retirement. Other consumers retain no
    /// encode coordinates and use the empty default.
    fn clear_etf_encode_traversal(&mut self) {}

    /// Run one bounded selected slice under the exact resident destination.
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure>;
}

/// Borrowed admission into the original yielding holder's output roots.
/// Capacity admission precedes every publication in the complete word batch.
#[doc(hidden)]
pub type YieldingEtfOutputRootAdmission<'a> = dyn FnMut(
        &[dreamvm_term::ExecutionWord],
        &mut Vec<YieldingRootId>,
    ) -> Result<(), YieldingResumeFailure>
    + 'a;

/// One qualified raw encode slice and its completed-output admission callback.
/// Returning true retains raw traversal in the original yielding holder.
#[doc(hidden)]
pub type YieldingEtfEncodeReader<'a> = dyn FnMut(
        &dreamvm_term::RegionSetTermReadLoan<'_>,
        dreamvm_term::ExecutionWord,
        u32,
        &mut YieldingEtfOutputRootAdmission<'_>,
    ) -> Result<bool, YieldingResumeFailure>
    + 'a;

#[cfg(test)]
mod selected_yielding_resume_tests {
    use core::num::NonZeroU64;

    use super::*;

    fn root(wrapper: u64, slot: usize, generation: u64) -> YieldingRootId {
        YieldingRootId::from_resident_parts(
            NonZeroU64::new(wrapper).unwrap(),
            slot,
            NonZeroU64::new(generation).unwrap(),
        )
    }

    struct ProjectionDestination {
        valid: YieldingRootId,
        length_badarg: Option<YieldingRootId>,
        reject_length_badarg: bool,
        window_behavior: WindowBehavior,
        installed_target: Option<YieldingRootId>,
        install_attempts: usize,
        reject_install: bool,
        checked_refreshes: Vec<bool>,
    }

    #[derive(Clone, Copy)]
    enum WindowBehavior {
        Available,
        Unavailable,
        TrueWithoutVisit,
        FalseAfterVisit,
        ErrorAfterVisit,
        Repeated,
    }

    impl ProjectionDestination {
        fn validate(&self, candidate: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            (candidate == self.valid)
                .then_some(())
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }
    }

    impl YieldingResumeDestination for ProjectionDestination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            unreachable!()
        }

        fn binary_len(
            &mut self,
            candidate: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            self.validate(candidate)?;
            Ok(Some(4))
        }

        fn copy_binary_window(
            &mut self,
            candidate: YieldingRootId,
            start: usize,
            destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            self.validate(candidate)?;
            let bytes = [10_u8, 20, 30, 40];
            let Some(end) = start.checked_add(destination.len()) else {
                return Ok(false);
            };
            let Some(source) = bytes.get(start..end) else {
                return Ok(false);
            };
            destination.copy_from_slice(source);
            Ok(true)
        }

        fn visit_binary_window(
            &mut self,
            candidate: YieldingRootId,
            start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            self.validate(candidate)?;
            let bytes = [10_u8, 20, 30, 40];
            let Some(end) = start.checked_add(len) else {
                return Ok(false);
            };
            let Some(source) = bytes.get(start..end) else {
                return Ok(false);
            };
            match self.window_behavior {
                WindowBehavior::Available => {
                    visitor.visit(source);
                    Ok(true)
                }
                WindowBehavior::Unavailable => Ok(false),
                WindowBehavior::TrueWithoutVisit => Ok(true),
                WindowBehavior::FalseAfterVisit => {
                    visitor.visit(source);
                    Ok(false)
                }
                WindowBehavior::ErrorAfterVisit => {
                    visitor.visit(source);
                    Err(YieldingResumeFailure::Projection)
                }
                WindowBehavior::Repeated => {
                    visitor.visit(source);
                    visitor.visit(source);
                    Ok(true)
                }
            }
        }

        fn visit_binary_window_pair(
            &mut self,
            left: YieldingRootId,
            left_start: usize,
            right: YieldingRootId,
            right_start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowPairVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            self.validate(left)?;
            self.validate(right)?;
            let bytes = [10_u8, 20, 30, 40];
            let Some(left_end) = left_start.checked_add(len) else {
                return Ok(false);
            };
            let Some(right_end) = right_start.checked_add(len) else {
                return Ok(false);
            };
            let Some(left) = bytes.get(left_start..left_end) else {
                return Ok(false);
            };
            let Some(right) = bytes.get(right_start..right_end) else {
                return Ok(false);
            };
            match self.window_behavior {
                WindowBehavior::Available => {
                    visitor.visit(left, right);
                    Ok(true)
                }
                WindowBehavior::Unavailable => Ok(false),
                WindowBehavior::TrueWithoutVisit => Ok(true),
                WindowBehavior::FalseAfterVisit => {
                    visitor.visit(left, right);
                    Ok(false)
                }
                WindowBehavior::ErrorAfterVisit => {
                    visitor.visit(left, right);
                    Err(YieldingResumeFailure::Projection)
                }
                WindowBehavior::Repeated => {
                    visitor.visit(left, right);
                    visitor.visit(left, right);
                    Ok(true)
                }
            }
        }

        fn small_integer(
            &mut self,
            candidate: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            self.validate(candidate)?;
            Ok(Some(7))
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            self.install_attempts += 1;
            match target {
                YieldingBuildTarget::Retained(root) => {
                    assert_eq!(root, self.valid);
                    assert_eq!(local_roots, &[self.valid]);
                }
                YieldingBuildTarget::Return => assert!(local_roots.is_empty()),
            }
            if self.reject_install {
                return Err(YieldingResumeFailure::RootInventory);
            }
            assert!(self.installed_target.is_none());
            self.installed_target = Some(self.valid);
            Ok(())
        }

        fn try_install_term_plan(
            &mut self,
            plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
            target: YieldingBuildTarget,
            refresh_capacity: bool,
        ) -> Result<bool, YieldingResumeFailure> {
            assert_eq!(plan.complete_heap_words(), Some(2));
            assert_eq!(local_roots, &[self.valid]);
            assert!(matches!(target, YieldingBuildTarget::Retained(root) if root == self.valid));
            self.checked_refreshes.push(refresh_capacity);
            match self.checked_refreshes.len() {
                4 => return Ok(false),
                5 => return Err(YieldingResumeFailure::RootInventory),
                _ => {}
            }
            self.installed_target = Some(self.valid);
            Ok(true)
        }

        fn install_return_owned_term_build(
            &mut self,
            _value: dreamvm_term::OwnedTerm,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), YieldingResumeFailure> {
            self.install_attempts += 1;
            if self.reject_install {
                return Err(YieldingResumeFailure::RootInventory);
            }
            assert!(self.installed_target.is_none());
            self.installed_target = Some(self.valid);
            Ok(())
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_length_badarg(
            &mut self,
            original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            self.validate(original)?;
            if self.reject_length_badarg {
                return Err(YieldingResumeFailure::Build);
            }
            self.length_badarg = Some(original);
            Ok(())
        }
    }

    #[test]
    fn checked_build_intervals_end_on_ordinary_operations_and_refusals() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let plan = || {
            dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
                let value = builder.small(7)?;
                let tail = builder.existing(roots.get(0).unwrap())?;
                let list = builder.cons(value, tail)?;
                builder.select_result(list)
            })
            .unwrap()
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(
            context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert!(
            context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert_eq!(
            context.small_integer(foreign),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert!(
            context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert!(
            !context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert_eq!(
            context.try_replace_root_with_plan(valid, &[valid], plan()),
            Err(YieldingResumeFailure::RootInventory),
        );
        assert!(
            context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert_eq!(
            context.roots_total_cmp(valid, valid),
            Err(YieldingResumeFailure::BackendInvariant),
            "unsupported ordering still ends the checked-build interval",
        );
        assert!(
            context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        let mut next_context = YieldingResumeContext::new(&mut destination);
        assert!(
            next_context
                .try_replace_root_with_plan(valid, &[valid], plan())
                .unwrap()
        );
        assert_eq!(next_context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(
            destination.checked_refreshes,
            [true, false, true, false, true, true, true, true]
        );
    }

    #[test]
    fn projections_reject_foreign_roots_without_mutating_host_scratch() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let mut context = YieldingResumeContext::new(&mut destination);

        assert_eq!(context.binary_len(valid).unwrap(), Some(4));
        assert_eq!(context.small_integer(valid).unwrap(), Some(7));
        let mut window = [0xa5; 2];
        assert!(context.copy_binary_window(valid, 1, &mut window).unwrap());
        assert_eq!(window, [20, 30]);

        let mut rejected = [0xa5; 2];
        assert_eq!(
            context.copy_binary_window(foreign, 1, &mut rejected),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(rejected, [0xa5; 2]);
        assert_eq!(
            context.binary_len(foreign),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
    }

    #[test]
    fn scoped_binary_window_enforces_the_backend_callback_protocol() {
        let valid = root(1, 0, 1);
        for (behavior, expected) in [
            (
                WindowBehavior::TrueWithoutVisit,
                YieldingResumeFailure::BackendInvariant,
            ),
            (
                WindowBehavior::FalseAfterVisit,
                YieldingResumeFailure::BackendInvariant,
            ),
            (
                WindowBehavior::ErrorAfterVisit,
                YieldingResumeFailure::BackendInvariant,
            ),
            (
                WindowBehavior::Repeated,
                YieldingResumeFailure::BackendInvariant,
            ),
        ] {
            let mut destination = ProjectionDestination {
                valid,
                length_badarg: None,
                reject_length_badarg: false,
                window_behavior: behavior,
                installed_target: None,
                install_attempts: 0,
                reject_install: false,
                checked_refreshes: Vec::new(),
            };
            let mut context = YieldingResumeContext::new(&mut destination);
            let mut callbacks = 0;
            assert_eq!(
                context.with_binary_window(valid, 1, 2, |bytes| {
                    callbacks += 1;
                    assert_eq!(bytes, [20, 30]);
                }),
                Err(expected)
            );
            assert!(callbacks <= 1, "the HRTB callback remains one-shot");
            assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        }

        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Unavailable,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        let mut callbacks = 0;
        assert_eq!(
            context
                .with_binary_window(valid, 0, 4, |_| callbacks += 1)
                .unwrap(),
            None
        );
        assert_eq!(callbacks, 0);

        destination.window_behavior = WindowBehavior::Available;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context
                .with_binary_window(valid, 0, 0, |bytes| bytes.len())
                .unwrap(),
            Some(0)
        );
    }

    #[test]
    fn scoped_binary_window_pair_is_one_shot_and_allows_the_same_root() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context
                .with_binary_window_pair(valid, 0, valid, 2, 2, |left, right| {
                    (left.to_vec(), right.to_vec())
                })
                .unwrap(),
            Some((vec![10, 20], vec![30, 40]))
        );
        let mut callbacks = 0;
        assert_eq!(
            context.with_binary_window_pair(valid, 0, foreign, 0, 1, |_, _| {
                callbacks += 1;
            }),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(callbacks, 0);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        for behavior in [
            WindowBehavior::TrueWithoutVisit,
            WindowBehavior::FalseAfterVisit,
            WindowBehavior::ErrorAfterVisit,
            WindowBehavior::Repeated,
        ] {
            destination.window_behavior = behavior;
            let mut context = YieldingResumeContext::new(&mut destination);
            let mut callbacks = 0;
            assert_eq!(
                context.with_binary_window_pair(valid, 0, valid, 0, 1, |_, _| {
                    callbacks += 1;
                }),
                Err(YieldingResumeFailure::BackendInvariant)
            );
            assert!(callbacks <= 1, "the paired HRTB callback remains one-shot");
        }

        destination.window_behavior = WindowBehavior::Unavailable;
        let mut context = YieldingResumeContext::new(&mut destination);
        let mut callbacks = 0;
        assert_eq!(
            context
                .with_binary_window_pair(valid, 0, valid, 0, 1, |_, _| callbacks += 1)
                .unwrap(),
            None
        );
        assert_eq!(callbacks, 0);
    }

    #[test]
    fn binary_window_root_replacement_ends_the_loan_before_install() {
        let valid = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let mut callbacks = 0;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(
            context
                .replace_root_from_binary_window(
                    valid,
                    1,
                    2,
                    valid,
                    &[valid],
                    |bytes, builder, roots| {
                        callbacks += 1;
                        assert_eq!(bytes, [20, 30]);
                        let retained = roots.get(0).expect("one retained test root");
                        let mut tail = builder.existing(retained)?;
                        for &byte in bytes.iter().rev() {
                            let byte = builder.small(i64::from(byte))?;
                            tail = builder.cons(byte, tail)?;
                        }
                        builder.select_result(tail)
                    },
                )
                .unwrap()
        );
        assert_eq!(callbacks, 1);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, Some(valid));
    }

    #[test]
    fn binary_window_root_replacement_failures_leave_target_unpublished() {
        let valid = root(1, 0, 1);
        let foreign = root(2, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Unavailable,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };

        let mut callbacks = 0;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(
            !context
                .replace_root_from_binary_window(valid, 0, 4, valid, &[valid], |_, _, _| {
                    callbacks += 1;
                    Ok(())
                },)
                .unwrap()
        );
        assert_eq!(callbacks, 0);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);
        assert_eq!(destination.installed_target, None);

        destination.window_behavior = WindowBehavior::Available;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context
                .replace_root_from_binary_window(foreign, 0, 1, valid, &[valid], |_, _, _| Ok(()),),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);
        assert_eq!(destination.installed_target, None);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.replace_root_from_binary_window(valid, 0, 1, valid, &[valid], |_, _, _| {
                Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)
            },),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);
        assert_eq!(destination.installed_target, None);

        destination.reject_install = true;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.replace_root_from_binary_window(
                valid,
                0,
                1,
                valid,
                &[valid],
                |_, builder, roots| {
                    let retained = roots.get(0).expect("one retained test root");
                    let retained = builder.existing(retained)?;
                    builder.select_result(retained)
                },
            ),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, None);
    }

    #[test]
    fn length_badarg_is_terminal_and_destination_failure_remains_retryable() {
        let original = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid: original,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        context.raise_length_badarg(original).unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert_eq!(destination.length_badarg, Some(original));

        let mut rejecting = ProjectionDestination {
            valid: original,
            length_badarg: None,
            reject_length_badarg: true,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: false,
            checked_refreshes: Vec::new(),
        };
        let mut context = YieldingResumeContext::new(&mut rejecting);
        assert_eq!(
            context.raise_length_badarg(original),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(rejecting.length_badarg, None);
    }

    #[test]
    fn return_term_rejection_retains_active_context_for_exact_retry() {
        let valid = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: true,
            checked_refreshes: Vec::new(),
        };

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.return_term(&[], |_, _| {
                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 0);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.return_term(&[], |builder, _| {
                let value = builder.small(7)?;
                builder.select_result(value)
            }),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, None);

        destination.reject_install = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context
            .return_term(&[], |builder, _| {
                let value = builder.small(7)?;
                builder.select_result(value)
            })
            .unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(destination.install_attempts, 2);
        assert_eq!(destination.installed_target, Some(valid));
    }

    #[test]
    fn owned_return_envelope_refusal_retains_active_context_for_exact_retry() {
        let valid = root(1, 0, 1);
        let mut destination = ProjectionDestination {
            valid,
            length_badarg: None,
            reject_length_badarg: false,
            window_behavior: WindowBehavior::Available,
            installed_target: None,
            install_attempts: 0,
            reject_install: true,
            checked_refreshes: Vec::new(),
        };
        let value = dreamvm_term::OwnedTerm::portable_small(17).unwrap();
        fn build<'build>(
            builder: &mut dreamvm_term::TermBuilder<'build>,
            roots: dreamvm_term::TermBuildRootCohort<'build>,
        ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
            let source = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            let result = builder.tuple(&[ok, source])?;
            builder.select_result(result)
        }
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.return_owned_term_build(value.clone(), build),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.install_attempts, 1);
        assert_eq!(destination.installed_target, None);

        destination.reject_install = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context.return_owned_term_build(value, build).unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(destination.install_attempts, 2);
        assert_eq!(destination.installed_target, Some(valid));
    }

    struct SemanticDestination {
        root: YieldingRootId,
        reject_map: bool,
        map_calls: usize,
        error_calls: usize,
        reject_error: bool,
        crypto_errors: Vec<CryptoHashNifErrorKind>,
        reject_crypto_error: bool,
    }

    impl YieldingResumeDestination for SemanticDestination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            (source == self.root)
                .then_some(source)
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            (root == self.root)
                .then_some(())
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn roots_equal(
            &mut self,
            left: YieldingRootId,
            right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            Ok(left == self.root && right == self.root)
        }

        fn root_hash(&mut self, root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            (root == self.root)
                .then_some(1)
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Ok(None)
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            Ok(false)
        }

        fn small_integer(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            (root == self.root)
                .then_some(Some(17))
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn number(
            &mut self,
            root: YieldingRootId,
        ) -> Result<Option<dreamvm_term::RegionSetNumber>, YieldingResumeFailure> {
            (root == self.root)
                .then_some(Some(dreamvm_term::RegionSetNumber::Small(17)))
                .ok_or(YieldingResumeFailure::InvalidRoot)
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn open_map_snapshot(
            &mut self,
            map: YieldingRootId,
            _direction: YieldingMapSnapshotDirection,
            _role: YieldingMapSnapshotRole,
            _order: YieldingMapSnapshotOrder,
        ) -> Result<Option<YieldingMapSnapshotId>, YieldingResumeFailure> {
            if map != self.root {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            Ok(Some(YieldingMapSnapshotId::from_resident_parts(
                NonZeroU64::new(1).unwrap(),
                0,
                NonZeroU64::new(1).unwrap(),
            )))
        }

        fn install_canonical_map(
            &mut self,
            target: YieldingRootId,
            pairs: &[(YieldingRootId, YieldingRootId)],
            order: YieldingCanonicalMapOrder,
            hashes: Option<&[u64]>,
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(hashes, None);
            assert_eq!(order, YieldingCanonicalMapOrder::SourceOrder);
            assert_eq!(target, self.root);
            assert_eq!(pairs, &[(self.root, self.root)]);
            self.map_calls += 1;
            if self.reject_map {
                Err(YieldingResumeFailure::Allocation)
            } else {
                Ok(())
            }
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            _local_roots: &[YieldingRootId],
            _target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_error_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            local_roots: &[YieldingRootId],
        ) -> Result<(), YieldingResumeFailure> {
            assert_eq!(local_roots, &[self.root]);
            self.error_calls += 1;
            if self.reject_error {
                Err(YieldingResumeFailure::Build)
            } else {
                Ok(())
            }
        }

        fn install_crypto_hash_nif_error(
            &mut self,
            kind: CryptoHashNifErrorKind,
        ) -> Result<(), YieldingResumeFailure> {
            self.crypto_errors.push(kind);
            if self.reject_crypto_error {
                Err(YieldingResumeFailure::RootInventory)
            } else {
                Ok(())
            }
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    #[test]
    fn semantic_projection_and_canonical_map_rejection_remain_retryable() {
        let root = root(1, 0, 1);
        let mut destination = SemanticDestination {
            root,
            reject_map: true,
            map_calls: 0,
            error_calls: 0,
            reject_error: false,
            crypto_errors: Vec::new(),
            reject_crypto_error: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.number(root).unwrap(),
            Some(dreamvm_term::RegionSetNumber::Small(17))
        );
        assert_eq!(
            context.replace_root_with_canonical_map(root, &[(root, root)]),
            Err(YieldingResumeFailure::Allocation)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.map_calls, 1);

        destination.reject_map = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context
            .replace_root_with_canonical_map(root, &[(root, root)])
            .unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.map_calls, 2);
    }

    #[test]
    fn generic_late_error_rejection_retains_active_context_for_exact_retry() {
        let root = root(1, 0, 1);
        let mut destination = SemanticDestination {
            root,
            reject_map: false,
            map_calls: 0,
            error_calls: 0,
            reject_error: true,
            crypto_errors: Vec::new(),
            reject_crypto_error: false,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.raise_error(&[root], |_, _| {
                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.error_calls, 0);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.raise_error(&[root], |builder, roots| {
                let reason = builder.existing(roots.get(0).unwrap())?;
                builder.select_result(reason)
            }),
            Err(YieldingResumeFailure::Build)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(destination.error_calls, 1);

        destination.reject_error = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context
            .raise_error(&[root], |builder, roots| {
                let reason = builder.existing(roots.get(0).unwrap())?;
                builder.select_result(reason)
            })
            .unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert_eq!(destination.error_calls, 2);
    }

    #[test]
    fn crypto_private_nif_error_refusal_restores_active_for_exact_retry() {
        let mut destination = SemanticDestination {
            root: root(1, 0, 1),
            reject_map: false,
            map_calls: 0,
            error_calls: 0,
            reject_error: false,
            crypto_errors: Vec::new(),
            reject_crypto_error: true,
        };
        let kind = CryptoHashNifErrorKind::XofLowLevel;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            context.raise_crypto_hash_nif_error(kind),
            Err(YieldingResumeFailure::RootInventory)
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);

        destination.reject_crypto_error = false;
        let mut context = YieldingResumeContext::new(&mut destination);
        context.raise_crypto_hash_nif_error(kind).unwrap();
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Raised);
        assert_eq!(destination.crypto_errors, [kind, kind]);
    }
}

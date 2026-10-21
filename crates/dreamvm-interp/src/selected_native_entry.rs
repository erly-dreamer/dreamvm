//! Accepted local-call handoff and the original interpreter's integer lender.
use super::*;
#[cfg(feature = "prepared-effect-loop-jit")]
use dreamvm_ir::FrameState;
use dreamvm_ir::{ExecutionAction, FunctionSourceIdentity, InstructionOffset, InstructionSource};
use dreamvm_native_statepoint::{
    INTEGER_CURRENT_Y_WORDS, INTEGER_RUNNING_X_WORDS, IntegerRecursionBeforeInstructionSite,
    IntegerRecursionInstructionDebit, StatepointLocation,
};
use std::sync::atomic::AtomicU64;

#[cfg(feature = "test-observability")]
std::thread_local! {
    static SCOPED_CALLER_ADMISSION_REFUSAL: std::cell::Cell<Option<(InstructionSource, bool)>> = const { std::cell::Cell::new(None) };
}

/// Refuse one exact scoped caller allocation before its original owner moves.
/// Returns whether the real admission boundary consumed the fault.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn with_native_scoped_caller_admission_refusal<R>(
    source: InstructionSource,
    run: impl FnOnce() -> R,
) -> (R, bool) {
    struct Restore(Option<(InstructionSource, bool)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SCOPED_CALLER_ADMISSION_REFUSAL.set(self.0);
        }
    }
    let _restore = Restore(SCOPED_CALLER_ADMISSION_REFUSAL.replace(Some((source, false))));
    let result = run();
    let refused = SCOPED_CALLER_ADMISSION_REFUSAL.get() == Some((source, true));
    (result, refused)
}

#[cfg(feature = "test-observability")]
type CallTraceFrontier = (
    InstructionSource,
    Option<Box<dyn for<'a> FnOnce(&mut dreamvm_process::ResidentOps<'a>)>>,
);
#[cfg(feature = "test-observability")]
std::thread_local! {
    static CALL_TRACE_FRONTIER: std::cell::RefCell<Option<CallTraceFrontier>> = const { std::cell::RefCell::new(None) };
}

/// Publish a real observer once after one exact call's empty trace admission.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn with_native_call_trace_frontier<R>(
    source: InstructionSource,
    publish: impl for<'a> FnOnce(&mut dreamvm_process::ResidentOps<'a>) + 'static,
    run: impl FnOnce() -> R,
) -> (R, bool) {
    struct Restore(Option<CallTraceFrontier>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CALL_TRACE_FRONTIER.with(|frontier| {
                frontier.replace(self.0.take());
            });
        }
    }
    let _restore = Restore(
        CALL_TRACE_FRONTIER
            .with(|frontier| frontier.replace(Some((source, Some(Box::new(publish)))))),
    );
    let result = run();
    let fired = CALL_TRACE_FRONTIER.with_borrow(|frontier| {
        frontier
            .as_ref()
            .is_some_and(|(_, publish)| publish.is_none())
    });
    (result, fired)
}

#[cfg(feature = "test-observability")]
pub(super) fn observe_native_call_trace_frontier(
    source: InstructionSource,
    resident_ops: &mut dreamvm_process::ResidentOps<'_>,
) {
    let publish = CALL_TRACE_FRONTIER.with_borrow_mut(|frontier| {
        frontier
            .as_mut()
            .filter(|(selected, _)| *selected == source)
            .and_then(|(_, publish)| publish.take())
    });
    if let Some(publish) = publish {
        publish(resident_ops);
    }
}

/// Readiness observation by the original VM's selected execution consumer.
#[doc(hidden)]
pub trait NativeLocalCallEntryProbe: Send + Sync {
    /// Observe an original admitted callee without granting invocation authority.
    fn should_nominate(
        &self,
        callable: &CallableGenerationLease,
        entry_ip: usize,
        arity: u32,
        bifs: &dreamvm_bif_erlang::BifTable,
        needs_word_transport: bool,
    ) -> bool;

    /// Inspect an already ready integer entry without cold nomination.
    /// Higher priority products must have an existing final refusal.
    fn ready_integer_entry(
        &self,
        _callable: &CallableGenerationLease,
        _entry_ip: usize,
        _arity: u32,
        _bifs: &dreamvm_bif_erlang::BifTable,
        _needs_word_transport: bool,
    ) -> bool {
        false
    }

    /// Observe an exact ready sealed term body, or submit its original cold source.
    ///
    /// A cold request returns false. Readiness grants no entry or binding
    /// authority and must name this callable generation, entry and arity.
    fn should_nominate_term_control(
        &self,
        _callable: &CallableGenerationLease,
        _entry_ip: usize,
        _arity: u32,
        _bifs: &dreamvm_bif_erlang::BifTable,
    ) -> bool {
        false
    }

    /// Observe an exact ready prepared-effect loop, independently of the
    /// scoped term-control product.
    #[cfg(feature = "prepared-effect-loop-jit")]
    fn should_nominate_prepared_effect_loop(
        &self,
        _callable: &CallableGenerationLease,
        _entry_ip: usize,
        _arity: u32,
        _bifs: &dreamvm_bif_erlang::BifTable,
    ) -> bool {
        false
    }
}

/// Inert value carried by one selected bounded native slot.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeIntegerSlot {
    /// A canonical signed small integer.
    Small(i64),
    /// Inert resident word, requalified by the original heap before publication.
    Resident(ProcessWord),
    /// Canonical nil used in dead slots.
    Nil,
    /// Interpreter control sentinel for an uninitialized frame slot.
    NonValue,
}
/// One original saved caller value and a non-term return coordinate.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeIntegerParent {
    /// Original saved caller Y0.
    pub y0: NativeIntegerSlot,
    /// Source offset plus one, kept outside the term bank.
    pub return_coordinate: u64,
}
/// Sole process-owned execution-word bank for one current integer invocation.
/// A sealed native exit qualifies its live masks before GC may visit the bank.
#[doc(hidden)]
pub struct NativeIntegerBank {
    pub x: [ExecutionWord; INTEGER_RUNNING_X_WORDS],
    pub y: [ExecutionWord; INTEGER_CURRENT_Y_WORDS],
    pub parents: Vec<dreamvm_native_statepoint::NativeIntegerParentWord>,
    pub(super) live_x: u8,
    pub(super) live_y: u8,
    pub(super) frozen: bool,
}

impl NativeIntegerBank {
    pub(super) fn try_new(
        capacity: usize,
        nil: ExecutionWord,
        non_value: ExecutionWord,
    ) -> Option<Self> {
        let mut parents = Vec::new();
        parents.try_reserve_exact(capacity).ok()?;
        parents.resize(
            capacity,
            dreamvm_native_statepoint::NativeIntegerParentWord {
                y0: nil,
                return_coordinate: 0,
            },
        );
        Some(Self {
            x: [nil; INTEGER_RUNNING_X_WORDS],
            y: [non_value; INTEGER_CURRENT_Y_WORDS],
            parents,
            live_x: 0,
            live_y: 0,
            frozen: false,
        })
    }
}

/// Scalar receipt for the original frozen bank, with no copied term cells.
#[doc(hidden)]
pub struct NativeIntegerBankResume {
    pub source: InstructionSource,
    pub frame_words: u16,
    pub parent_count: usize,
    pub reductions: i32,
    pub observed_epoch: u64,
}

fn native_integer_word(
    slot: NativeIntegerSlot,
) -> Result<ExecutionWord, NativeLocalCallEntryRefusal> {
    let proof = dreamvm_term::execution_word_proof();
    match slot {
        NativeIntegerSlot::Small(value) => proof
            .small(value)
            .map_err(|_| NativeLocalCallEntryRefusal::Slot),
        NativeIntegerSlot::Resident(word) => Ok(word),
        NativeIntegerSlot::Nil => Ok(proof.nil()),
        NativeIntegerSlot::NonValue => Ok(proof.non_value()),
    }
}

fn native_integer_slot(
    word: ExecutionWord,
) -> Result<NativeIntegerSlot, NativeLocalCallEntryRefusal> {
    use dreamvm_term::DecodedExecutionWord;
    match dreamvm_term::execution_word_proof()
        .classify(word)
        .map_err(|_| NativeLocalCallEntryRefusal::Slot)?
    {
        DecodedExecutionWord::Small(value) => Ok(NativeIntegerSlot::Small(value)),
        DecodedExecutionWord::Nil => Ok(NativeIntegerSlot::Nil),
        DecodedExecutionWord::NonValue => Ok(NativeIntegerSlot::NonValue),
        DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::Direct(_)
        | DecodedExecutionWord::External(_) => Ok(NativeIntegerSlot::Resident(word)),
    }
}
/// Typed current frame with inert values and no heap ownership capability.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeIntegerFrame {
    /// Complete bounded current X bank.
    pub x: [NativeIntegerSlot; INTEGER_RUNNING_X_WORDS],
    /// Complete bounded current Y bank.
    pub y: [NativeIntegerSlot; INTEGER_CURRENT_Y_WORDS],
    /// Original current Y frame extent.
    pub frame_words: u16,
    /// Active original parent prefix.
    pub parent_count: usize,
    /// Exact original before-instruction source.
    pub source: InstructionSource,
    /// Zero for fresh entry, otherwise source offset plus one.
    pub resume: u64,
    /// Remaining original slot reductions.
    pub reductions: i32,
    /// Original observed VM code epoch.
    pub observed_epoch: u64,
}
/// Refusal leaves the original interpreter state intact.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NativeLocalCallEntryRefusal {
    #[error("native local entry no longer belongs to the original call")]
    /// Original accepted call identity no longer matches.
    Stale,
    #[error("native local entry requires canonical integer slots")]
    /// A required slot is outside the canonical integer subset.
    Slot,
    #[error("native local entry control storage is unavailable")]
    /// Original stack storage cannot be admitted.
    Allocation,
    #[error("native local entry publication disagrees with original semantics")]
    /// The complete packet publication does not match source semantics.
    Publication,
}
/// Original accepted local-call shape.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeLocalCallKind {
    /// A normal call has installed its ordinary return frame.
    Call,
    /// A tail call has installed any required trace sentinel.
    Only,
}
/// Entry contract selected by the ordinary interpreter call site.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeLocalCallEntryMode {
    /// Retain the current dispatcher for the accepted integer entry.
    Direct,
    /// The accepted entry needs the current slot Dispatcher and BIF context.
    TermControl,
    /// The accepted entry uses the original Dispatcher for a prepared effect.
    #[cfg(feature = "prepared-effect-loop-jit")]
    PreparedEffectLoop,
}
impl NativeLocalCallEntryMode {
    pub(crate) fn retains_dispatcher(&self) -> bool {
        match self {
            Self::Direct => true,
            Self::TermControl => true,
            #[cfg(feature = "prepared-effect-loop-jit")]
            Self::PreparedEffectLoop => true,
        }
    }
}
/// Exact accepted local call. This retains its original callable owner.
#[doc(hidden)]
pub struct NativeLocalCallEntryRequest {
    owner: ExecutionModuleDispatchBorrow,
    generation: core::num::NonZeroU64,
    entry_ip: usize,
    arity: u32,
    kind: NativeLocalCallKind,
    entry_mode: NativeLocalCallEntryMode,
    return_resume: bool,
    slot_steps: u32,
}
/// Transient original entry preparation; commit alone advances the process
/// generation and installs its actual active state after the callee boundary.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeEntrySelection {
    Nominate,
    ReadyInteger,
}
struct PreparedNativeLocalCallEntry {
    request: NativeLocalCallEntryRequest,
    commit: NativeLocalCallEntryCommit,
}
pub(super) struct NativeLocalCallEntryCommit {
    source: InstructionSource,
    observed: u64,
    next: core::num::NonZeroU64,
}
/// Transient qualification of an unpaid retained user call. It owns no
/// alternate process state; the candidate owns its original entry request.
#[doc(hidden)]
pub struct NativeReadyExternalCall {
    commit: NativeLocalCallEntryCommit,
    caller_generation: core::num::NonZeroU64,
    source: InstructionSource,
    capacity: Option<usize>,
}
/// Invocation-local exact future source, prepared before any machine loan.
/// Its private constructor does not pay a call or install an active child.
#[cfg(feature = "integer-machine-child-jit")]
#[doc(hidden)]
pub struct NativeMachineChildSite {
    caller_generation: core::num::NonZeroU64,
    source: InstructionSource,
    successor: InstructionSource,
    commit: NativeLocalCallEntryCommit,
    debit: u32,
    capacity: Option<(usize, usize)>,
}
#[cfg(feature = "integer-machine-child-jit")]
impl NativeMachineChildSite {
    /// Exact unpaid original source; this is never the caller entry IP.
    pub fn source(&self) -> InstructionSource {
        self.source
    }
    /// Exact original CallReturn successor.
    pub fn successor(&self) -> InstructionSource {
        self.successor
    }
    /// Shared callable/code policy epoch observed while resolving the target.
    pub fn observed_epoch(&self) -> u64 {
        self.commit.observed
    }
    /// Exact already-admitted child entry for an unchanged fresh refusal.
    pub fn child_entry_source(&self) -> InstructionSource {
        self.commit.source
    }
    /// Original selected instruction charge, paid by generated admission once.
    pub fn debit(&self) -> u32 {
        self.debit
    }
}
struct QualifiedNativeExternalCall {
    callable: CallableGenerationLease,
    entry_ip: usize,
    arity: u32,
    caller_source: InstructionSource,
    commit: NativeLocalCallEntryCommit,
}
impl std::fmt::Debug for NativeLocalCallEntryRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeLocalCallEntryRequest")
            .field("entry_ip", &self.entry_ip)
            .field("arity", &self.arity)
            .finish_non_exhaustive()
    }
}
impl NativeLocalCallEntryRequest {
    /// Whether an actual restored caller frame requests reentry.
    pub fn is_return_resume(&self) -> bool {
        self.return_resume
    }
    /// Compare two original invocation requests without exposing their nonce.
    pub fn same_invocation(&self, other: &Self) -> bool {
        self.generation == other.generation && Arc::ptr_eq(&self.owner.0, &other.owner.0)
    }
    /// Borrow the actual admitted callable generation, never a rebuilt owner.
    pub fn callable(&self) -> &CallableGenerationLease {
        match &self.owner.0.kind {
            ExecutionModuleOwnerKind::Callable(lease) => lease,
            _ => unreachable!("native request retains callable owner"),
        }
    }
    /// Original accepted callee instruction offset.
    pub fn entry_ip(&self) -> usize {
        self.entry_ip
    }
    /// Original accepted call shape.
    pub fn kind(&self) -> NativeLocalCallKind {
        self.kind
    }
    /// Entry contract chosen by the original interpreter call site.
    pub fn entry_mode(&self) -> NativeLocalCallEntryMode {
        self.entry_mode
    }
    /// Argument prefix admitted by the original local call.
    pub fn arity(&self) -> u32 {
        self.arity
    }
    /// Source instructions already dispatched in this scheduler slot.
    pub fn slot_steps(&self) -> u32 {
        self.slot_steps
    }
    /// Publish the live Dispatcher source count into a synchronous entry handoff.
    pub(crate) fn set_slot_steps(&mut self, steps: u32) {
        self.slot_steps = steps;
    }
}
#[derive(Default)]
pub(super) struct NativeLocalCallControl {
    next: Option<core::num::NonZeroU64>,
    pub(super) active: Option<NativeLocalCallState>,
    pub(super) bank: Option<NativeIntegerBank>,
    pub(super) pending_external: Option<NativeExternalCallerAttachmentBox>,
    external_spare: Option<NativeExternalCallerAttachmentBox>,
    pub(super) retained_call_frames: usize,
    pub(super) retained_stack_caller_banks: usize,
    pub(super) native_return_trace_frames: usize,
}
impl NativeLocalCallControl {
    pub(super) fn frozen_bank(&self) -> Option<(&NativeIntegerBank, usize)> {
        let bank = self.bank.as_ref()?;
        if !bank.frozen {
            return None;
        }
        let parents = self.active.as_ref()?.parents;
        assert!(
            parents <= bank.parents.len(),
            "frozen native parent prefix fits bank"
        );
        Some((bank, parents))
    }
}
/// Inert control retirement owned by one actual ordinary return frame.
#[doc(hidden)]
pub trait NativeExternalCallerRetirement: Send + Sync {
    /// Mark normal Return before the original frame consumes this hook.
    fn returned(&mut self);
}
impl<T: NativeExternalCallerRetirement> NativeExternalCallerRetirement for [T; 1] {
    fn returned(&mut self) {
        self[0].returned();
    }
}
pub(super) fn native_term_operation_matches_instruction(
    operation: dreamvm_native_statepoint::TermControlOperation,
    instruction: &Instruction,
) -> bool {
    use dreamvm_native_statepoint::TermControlOperation as Operation;
    matches!(
        (operation, instruction),
        (Operation::Move, Instruction::Move { .. })
            | (
                Operation::Allocate,
                Instruction::Allocate { .. } | Instruction::AllocateHeap { .. }
            )
            | (Operation::Deallocate, Instruction::Deallocate { .. })
            | (Operation::Trim, Instruction::Trim { .. })
            | (Operation::IsInteger, Instruction::IsInteger { .. })
            | (Operation::IsGe, Instruction::IsGe { .. })
            | (Operation::GcBif2, Instruction::GcBif2 { .. })
            | (Operation::CallOnly, Instruction::CallOnly { .. })
            | (Operation::InitYregs, Instruction::InitYregs { .. })
            | (Operation::Bif0, Instruction::Bif0 { .. })
            | (Operation::Send, Instruction::Send)
            | (Operation::LoopRec, Instruction::LoopRec { .. })
            | (Operation::LoopRecEnd, Instruction::LoopRecEnd { .. })
            | (Operation::RemoveMessage, Instruction::RemoveMessage)
            | (Operation::Wait, Instruction::Wait { .. })
            | (Operation::Badmatch, Instruction::Badmatch { .. })
            | (Operation::SelectVal, Instruction::SelectVal { .. })
    )
}

#[derive(Debug)]
pub(super) struct NativeExternalCallerAttachmentBox(Box<[NativeExternalCallerAttachment; 1]>);
impl std::ops::Deref for NativeExternalCallerAttachmentBox {
    type Target = NativeExternalCallerAttachment;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}
impl std::ops::DerefMut for NativeExternalCallerAttachmentBox {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}
impl NativeExternalCallerAttachmentBox {
    pub(super) fn try_new(
        retirement: Option<Box<dyn NativeExternalCallerRetirement>>,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        let mut exact = Vec::new();
        exact
            .try_reserve_exact(1)
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        if exact.capacity() != 1 {
            return Err(NativeLocalCallEntryRefusal::Allocation);
        }
        exact.push(NativeExternalCallerAttachment {
            state: None,
            bank: None,
            continuation_live_y: 0,
            y_hole_start: 0,
            successor: None,
            retirement,
        });
        let singleton = exact
            .into_boxed_slice()
            .try_into()
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        Ok(Self(singleton))
    }
}
pub(super) struct NativeExternalCallerAttachment {
    pub(super) state: Option<NativeLocalCallState>,
    pub(super) bank: Option<NativeIntegerBank>,
    continuation_live_y: u8,
    y_hole_start: usize,
    pub(super) successor: Option<InstructionSource>,
    retirement: Option<Box<dyn NativeExternalCallerRetirement>>,
}
impl NativeExternalCallerAttachment {
    pub(super) fn frozen_bank(&self) -> Option<(&NativeIntegerBank, usize)> {
        let bank = self.bank.as_ref()?;
        let parents = self.state.as_ref()?.parents;
        assert!(bank.frozen && parents <= bank.parents.len());
        Some((bank, parents))
    }

    pub(super) fn frozen_bank_mut(&mut self) -> Option<(&mut NativeIntegerBank, usize)> {
        let parents = self.state.as_ref()?.parents;
        let bank = self.bank.as_mut()?;
        assert!(bank.frozen && parents <= bank.parents.len());
        Some((bank, parents))
    }
}
impl std::fmt::Debug for NativeExternalCallerAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeExternalCallerAttachment")
            .field("successor", &self.successor)
            .finish_non_exhaustive()
    }
}
pub(super) struct NativeLocalCallState {
    owner: ExecutionModuleDispatchBorrow,
    generation: core::num::NonZeroU64,
    entry_ip: usize,
    arity: u32,
    kind: NativeLocalCallKind,
    entry_mode: NativeLocalCallEntryMode,
    base_y: usize,
    base_words: usize,
    base_calls: usize,
    capacity: usize,
    pub(super) parents: usize,
    frame_words: u16,
    resume: u64,
    source: InstructionSource,
    observed: u64,
    paid: Option<u32>,
    returned_x_clobber: bool,
}
impl NativeLocalCallState {
    #[cfg(test)]
    pub(crate) fn new_for_debugger_test(owner: ExecutionModuleDispatchBorrow, arity: u32) -> Self {
        let module = owner.module().semantic_identity();
        Self {
            owner,
            generation: core::num::NonZeroU64::MIN,
            entry_ip: 0,
            arity,
            kind: NativeLocalCallKind::Call,
            entry_mode: NativeLocalCallEntryMode::Direct,
            base_y: 0,
            base_words: 0,
            base_calls: 0,
            capacity: 4,
            parents: 0,
            frame_words: 0,
            resume: 0,
            source: InstructionSource {
                function: FunctionSourceIdentity {
                    module,
                    entry: Label::NO_FAIL,
                },
                offset: InstructionOffset::new(0),
            },
            observed: 0,
            paid: None,
            returned_x_clobber: false,
        }
    }
}
// One instruction's move-only debit retirement, retained only across a
// pre-body scheduling or retained-frame trace checkpoint. It owns no resident
// word roots.
pub(super) struct ConsumedNativeInstructionDebit {
    active: Option<NativeLocalCallState>,
    pending_external: Option<(core::num::NonZeroU64, u32)>,
}

impl ConsumedNativeInstructionDebit {
    pub(super) fn restore(
        self,
        process: &mut ProcessImpl,
        ip: usize,
        owner: &ExecutionModuleOwner,
    ) -> bool {
        if self.active.is_some() && process.native_local_call.active.is_some() {
            return false;
        }
        if let Some((generation, _)) = self.pending_external
            && !process
                .native_local_call
                .pending_external
                .as_ref()
                .and_then(|attachment| attachment.state.as_ref())
                .is_some_and(|state| {
                    state.generation == generation
                        && state.source.offset.index() == ip
                        && state.owner.same_owner(owner)
                        && state.paid.is_none()
                })
        {
            return false;
        }
        if let Some(active) = self.active {
            process.gates.note_native_state();
            process.native_local_call.active = Some(active);
        }
        if let Some((_, paid)) = self.pending_external {
            process
                .native_local_call
                .pending_external
                .as_mut()
                .and_then(|attachment| attachment.state.as_mut())
                .expect("the exact original caller debit was qualified")
                .paid = Some(paid);
        }
        true
    }
}

/// Scoped lender of the original interpreter and its current term owner.
#[doc(hidden)]
pub struct NativeLocalCallLoan<'loan, 'heap> {
    process: &'loan mut ProcessImpl,
    heap: &'loan mut dreamvm_gc::ProcessTermScope<'heap>,
    request: &'loan NativeLocalCallEntryRequest,
    published: bool,
}

/// Original context-backed call custody with no retained process or heap borrow.
///
/// The Dispatcher remains the sole process owner. Process and slot BIF context
/// are lent only inside one operation callback, then returned before another
/// dispatcher service can run. A runtime-owner borrow is joined to the current
/// process key at entry and keeps that identity domain live for this loan; when
/// absent, each operation repeats the full key validation.
#[doc(hidden)]
pub struct NativeLocalCallContextLoan<'loan, 'dispatch, 'heap> {
    dispatcher: &'loan mut Dispatcher<'dispatch, 'heap>,
    request: &'loan NativeLocalCallEntryRequest,
    identity_runtime_owner: Option<&'loan dreamvm_term::VmIdentityRuntimeOwner>,
    published: bool,
}

pub(super) enum NativeCallExtDispatchOutcome {
    Completed { next_ip: usize },
    Handoff { pending: Option<InterpError> },
    Pending(InterpError),
}

fn checked_call_ext_successor(
    source_ip: usize,
    success_ip: usize,
) -> Result<usize, NativeLocalCallEntryRefusal> {
    let canonical_success_ip = source_ip
        .checked_add(1)
        .ok_or(NativeLocalCallEntryRefusal::Publication)?;
    if success_ip != canonical_success_ip {
        return Err(NativeLocalCallEntryRefusal::Publication);
    }
    Ok(canonical_success_ip)
}

/// Result of one source-qualified CallExt dispatched under a prepared effect
/// scope. Only `PreparedCompleted` permits the generated caller to continue.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
pub enum NativePreparedCallExtOutcome {
    /// The exact selected prepared BIF completed and retained its successor.
    PreparedCompleted { next_ip: usize },
    /// Canonical bytecode dispatch completed, so generated execution retires.
    Completed { next_ip: usize },
    /// The original dispatcher transferred ownership or requested a boundary.
    Handoff { pending: Option<InterpError> },
    /// The original dispatcher retained its exact pending outcome.
    Pending(InterpError),
}

/// Scalar receipt for one exact source boundary in a prepared effect loop.
///
/// The plan supplies the source identity and live-register roles. This value
/// carries only the generated scalar state needed to publish that source into
/// the original Dispatcher.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativePreparedEffectLoopSourceReceipt {
    /// Dense source ordinal in the bound plan.
    pub ordinal: u32,
    /// Exact source opcode debit already charged by the generated body.
    pub paid_debit: u32,
    /// Completed source steps before the current instruction.
    pub slot_steps_before: u32,
    /// Completed source steps including the current instruction attempt.
    pub slot_steps_after: u32,
    /// Original reduction count after the current opcode debit.
    pub fcalls: i32,
    /// Current Small loop counter in generated scalar state.
    pub counter: i64,
    /// Exact logical frame before the current source instruction.
    pub frame: FrameState,
    /// Current source-qualified X live hint, when one is active.
    pub gc_live: Option<u16>,
}

/// Callout kinds shared with the private prepared-effect native ABI.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum NativePreparedEffectLoopCalloutKind {
    /// Dispatch the exact canonical CallExt source through the prepared BIF.
    Effect = 1,
    /// Retry the already-paid Allocate after the generated capacity check.
    AllocateMiss = 2,
    /// Execute the source Deallocate and following source-atomic CallOnly.
    TailTransfer = 3,
    /// Retire before exposing the exact source to bytecode.
    BeforeInstruction = 4,
    /// Retire with the original budget or pressure yield at this source.
    BudgetYield = 5,
}

#[cfg(feature = "prepared-effect-loop-jit")]
impl TryFrom<u32> for NativePreparedEffectLoopCalloutKind {
    type Error = NativeLocalCallEntryRefusal;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Effect),
            2 => Ok(Self::AllocateMiss),
            3 => Ok(Self::TailTransfer),
            4 => Ok(Self::BeforeInstruction),
            5 => Ok(Self::BudgetYield),
            _ => Err(NativeLocalCallEntryRefusal::Publication),
        }
    }
}

/// Typed result after a prepared-effect owner callout.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
pub enum NativePreparedEffectLoopCalloutOutcome {
    /// The exact operation completed and refreshed the generated scalar state.
    Continue {
        /// Exact next source selected by the sealed plan.
        next_ip: usize,
        /// Original-owner facts for that successor source.
        refreshed: NativePreparedEffectLoopEntryReceipt,
    },
    /// A pre-publication check refused; canonical bytecode still owns the
    /// current original source and can resume without replaying a source that
    /// was run by the generated body.
    Declined,
    /// Canonical dispatch completed, so native execution must retire.
    Completed { next_ip: usize },
    /// The exact paid source is published for ordinary bytecode execution.
    BeforeInstruction,
    /// The exact paid source is published as the original budget yield.
    BudgetYield,
    /// Original dispatch retained a scheduler-owned pending outcome.
    Pending(InterpError),
    /// Original dispatch transferred execution to another owner or boundary.
    Handoff { pending: Option<InterpError> },
    /// An invariant failed after publication; replay is forbidden.
    ProtocolFailure,
}

/// Owner facts captured before entering one prepared-effect body.
///
/// This carries only scalar facts. The Process X/Y banks remain the sole term
/// roots, and the capacity snapshot is valid only for this uninterrupted
/// Dispatcher loan.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct NativePreparedEffectLoopEntryReceipt {
    /// Dense source ordinal represented by these current owner facts.
    pub ordinal: u32,
    /// Canonical Small value of the original count argument.
    pub counter: i64,
    /// Remaining original slot reductions.
    pub fcalls: i32,
    /// Original Dispatcher source-step count at admission.
    pub slot_steps: u32,
    /// Existing source-qualified GC live hint, if present.
    pub gc_live: Option<u16>,
    /// Logical frame at the source-plan entry.
    pub frame: FrameState,
    /// Immutable capacity facts from the original current-process lender.
    pub capacity: dreamvm_term::YoungCapacitySnapshot,
    /// Whether this original Dispatcher quantum may yield on pressure.
    pub yield_enabled: bool,
}

/// One plan binding retained for the complete prepared-effect invocation.
///
/// The binding borrows the original callable module and the sealed source
/// plan. It is created once before native execution; source callouts resolve
/// through it instead of rebuilding the whole execution binding.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
pub struct NativePreparedEffectLoopLoan<'scope, 'loan, 'dispatch, 'heap, 'plan> {
    original: &'scope mut NativeLocalCallContextLoan<'loan, 'dispatch, 'heap>,
    plan: &'plan dreamvm_native_statepoint::PreparedEffectLoopPlan,
    binding: dreamvm_ir::CompilerExecutionBinding<'scope, 'plan>,
    last_published_steps: u32,
    /// Source role map matching the canonical Process X/Y banks.
    materialized_ordinal: u32,
    /// Last source-proven live hint published to the original process.
    gc_live: Option<u16>,
    /// Distinguishes an initial `None` live hint from an uninitialized loan.
    gc_live_initialized: bool,
}

#[cfg(feature = "prepared-effect-loop-jit")]
#[derive(Clone, Copy)]
struct PreparedEffectLoopRootMove {
    source: Register,
    destination: Register,
}

#[cfg(feature = "prepared-effect-loop-jit")]
#[derive(Clone, Copy)]
struct PreparedEffectLoopImmediateWrite {
    destination: Register,
    value: dreamvm_native_statepoint::PreparedEffectLoopValue,
}

#[cfg(feature = "prepared-effect-loop-jit")]
struct PreparedEffectLoopMaterialization {
    ordinal: u32,
    from_frame: FrameState,
    to_frame: FrameState,
    root_moves: smallvec::SmallVec<[PreparedEffectLoopRootMove; 4]>,
    immediate_writes: smallvec::SmallVec<[PreparedEffectLoopImmediateWrite; 4]>,
    scratch: Register,
    close_atomic_tail_frame: bool,
}

#[cfg(feature = "prepared-effect-loop-jit")]
fn prepared_effect_loop_registers() -> impl Iterator<Item = Register> {
    (0..16).map(Register::X).chain((0..2).map(Register::Y))
}

#[cfg(feature = "prepared-effect-loop-jit")]
fn prepared_effect_loop_frame_slots(frame: FrameState) -> Option<u16> {
    match frame {
        FrameState::NoFrame => Some(0),
        FrameState::Open { slots: 2 } => Some(2),
        FrameState::Open { .. } => None,
    }
}

#[cfg(feature = "prepared-effect-loop-jit")]
fn prepared_effect_loop_physical_frame_matches(
    process: &ProcessImpl,
    request: &NativeLocalCallEntryRequest,
    frame: FrameState,
) -> bool {
    let Some(state) = process.native_local_call.active.as_ref() else {
        return false;
    };
    let Some(slots) = prepared_effect_loop_frame_slots(frame) else {
        return false;
    };
    let slots = usize::from(slots);
    let expected_stack_words = if slots == 0 {
        Some(state.base_words)
    } else {
        state.base_words.checked_add(slots.saturating_add(1))
    };
    state.generation == request.generation
        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
        && usize::from(state.frame_words) == slots
        && state.base_y.checked_add(slots) == Some(process.y_top)
        && expected_stack_words == Some(process.stack_words)
}

#[cfg(feature = "prepared-effect-loop-jit")]
fn prepared_effect_loop_immediate_word(
    process: &ProcessImpl,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &NativeLocalCallEntryRequest,
    plan: &dreamvm_native_statepoint::PreparedEffectLoopPlan,
    value: dreamvm_native_statepoint::PreparedEffectLoopValue,
    counter: i64,
) -> Result<ProcessWord, NativeLocalCallEntryRefusal> {
    use dreamvm_native_statepoint::PreparedEffectLoopValue as Value;

    match value {
        Value::Small(value) => terms
            .small_word(value)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication),
        Value::Atom(atom) => terms
            .atom_word(request.owner.atom(atom))
            .map_err(|_| NativeLocalCallEntryRefusal::Publication),
        Value::Nil => Ok(process.nil_word),
        Value::CounterMinusOne(argument) if argument == plan.shape().count_argument => terms
            .small_word(counter)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication),
        Value::Argument(_) | Value::EffectResult | Value::CounterMinusOne(_) => {
            Err(NativeLocalCallEntryRefusal::Publication)
        }
    }
}

#[cfg(feature = "prepared-effect-loop-jit")]
#[expect(
    clippy::too_many_arguments,
    reason = "validate the current and target source against the original slot and paid receipt"
)]
fn prepare_prepared_effect_loop_materialization(
    process: &mut ProcessImpl,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &NativeLocalCallEntryRequest,
    plan: &dreamvm_native_statepoint::PreparedEffectLoopPlan,
    current: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    target: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    receipt: NativePreparedEffectLoopSourceReceipt,
    dispatcher_steps: u32,
) -> Result<PreparedEffectLoopMaterialization, NativeLocalCallEntryRefusal> {
    use dreamvm_native_statepoint::PreparedEffectLoopValue as Value;

    if receipt.ordinal != target.ordinal
        || receipt.frame != target.pre_frame
        || receipt.slot_steps_after != receipt.slot_steps_before.saturating_add(1)
        || receipt.slot_steps_before < dispatcher_steps
        || current.source.function != target.source.function
        || !prepared_effect_loop_physical_frame_matches(process, request, current.pre_frame)
    {
        return Err(NativeLocalCallEntryRefusal::Publication);
    }

    let Some(from_slots) = prepared_effect_loop_frame_slots(current.pre_frame) else {
        return Err(NativeLocalCallEntryRefusal::Publication);
    };
    let Some(to_slots) = prepared_effect_loop_frame_slots(target.pre_frame) else {
        return Err(NativeLocalCallEntryRefusal::Publication);
    };
    let opening = from_slots == 0 && to_slots != 0;
    let closing = from_slots != 0 && to_slots == 0;
    if closing {
        let deallocate = plan
            .sites()
            .get(
                usize::try_from(plan.shape().deallocate)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .filter(|site| site.ordinal == plan.shape().deallocate)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let instruction = request
            .owner
            .module()
            .instructions
            .get(deallocate.source.offset.index())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if target.ordinal != plan.shape().backedge
            || target.operation != dreamvm_native_statepoint::PreparedEffectLoopOperation::CallOnly
            || deallocate.operation
                != dreamvm_native_statepoint::PreparedEffectLoopOperation::Deallocate
            || !matches!(
                instruction,
                Instruction::Deallocate { n } if *n == plan.shape().frame_slots
            )
            || !request
                .owner
                .module()
                .is_source_atomic_tail_call_deallocation(deallocate.source.offset.index())
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
    }

    let mut root_moves = smallvec::SmallVec::<[PreparedEffectLoopRootMove; 4]>::new();
    let mut immediate_writes = smallvec::SmallVec::<[PreparedEffectLoopImmediateWrite; 4]>::new();

    for destination in prepared_effect_loop_registers() {
        if !target.initialized.contains(destination) {
            continue;
        }
        let value = target
            .registers_before
            .value(destination)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        match value {
            Value::Small(_) | Value::Atom(_) | Value::Nil | Value::CounterMinusOne(_) => {
                let _ = prepared_effect_loop_immediate_word(
                    process,
                    terms,
                    request,
                    plan,
                    value,
                    receipt.counter,
                )?;
                immediate_writes
                    .try_reserve(1)
                    .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
                immediate_writes.push(PreparedEffectLoopImmediateWrite { destination, value });
            }
            Value::Argument(_) | Value::EffectResult => {
                let source = prepared_effect_loop_registers()
                    .find(|register| {
                        current.initialized.contains(*register)
                            && current.registers_before.value(*register) == Some(value)
                    })
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                process
                    .resident_process_word(source)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                if source != destination {
                    root_moves
                        .try_reserve(1)
                        .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
                    root_moves.push(PreparedEffectLoopRootMove {
                        source,
                        destination,
                    });
                }
            }
        }
    }

    let scratch = prepared_effect_loop_registers()
        .filter(|register| matches!(register, Register::X(_)))
        .find(|register| {
            !current.initialized.contains(*register)
                && !target.initialized.contains(*register)
                && current.registers_before.value(*register).is_none()
                && target.registers_before.value(*register).is_none()
                && root_moves.iter().all(|movement| {
                    movement.source != *register && movement.destination != *register
                })
                && immediate_writes
                    .iter()
                    .all(|write| write.destination != *register)
        })
        .ok_or(NativeLocalCallEntryRefusal::Publication)?;

    // Turn the simultaneous root assignment into an owner-local copy schedule.
    // Cycles use one dead X register. No term word enters this schedule.
    let mut pending = root_moves;
    let mut ordered = smallvec::SmallVec::<[PreparedEffectLoopRootMove; 4]>::new();
    while !pending.is_empty() {
        ordered
            .try_reserve(1)
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        let ready = pending.iter().position(|movement| {
            pending
                .iter()
                .all(|other| other.source != movement.destination)
        });
        if let Some(index) = ready {
            ordered.push(pending.remove(index));
            continue;
        }

        let save = pending[0].source;
        ordered.push(PreparedEffectLoopRootMove {
            source: save,
            destination: scratch,
        });
        for movement in &mut pending {
            if movement.source == save {
                movement.source = scratch;
            }
        }
    }

    let x_required = prepared_effect_loop_registers()
        .filter_map(|register| match register {
            Register::X(index) => Some(index),
            Register::Y(_) => None,
        })
        .filter(|index| {
            target.initialized.contains(Register::X(*index))
                || *index
                    == match scratch {
                        Register::X(index) => index,
                        Register::Y(_) => unreachable!(),
                    }
        })
        .max()
        .map(|index| usize::from(index) + 1)
        .unwrap_or(0);
    if x_required > process.x_regs.len() {
        process
            .x_regs
            .try_reserve_exact(x_required - process.x_regs.len())
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        if process.x_regs.capacity() < x_required {
            return Err(NativeLocalCallEntryRefusal::Allocation);
        }
    }

    if opening {
        let state = process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let new_top = state
            .base_y
            .checked_add(usize::from(to_slots))
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if new_top > process.y_stack.len() {
            process
                .y_stack
                .try_reserve_exact((new_top - process.y_stack.len()))
                .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
            if process.y_stack.capacity() < new_top {
                return Err(NativeLocalCallEntryRefusal::Allocation);
            }
        }
    }

    Ok(PreparedEffectLoopMaterialization {
        ordinal: target.ordinal,
        from_frame: current.pre_frame,
        to_frame: target.pre_frame,
        root_moves: ordered,
        immediate_writes,
        scratch,
        close_atomic_tail_frame: closing,
    })
}

#[cfg(feature = "prepared-effect-loop-jit")]
fn apply_prepared_effect_loop_materialization(
    process: &mut ProcessImpl,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &NativeLocalCallEntryRequest,
    plan: &dreamvm_native_statepoint::PreparedEffectLoopPlan,
    receipt: NativePreparedEffectLoopSourceReceipt,
    materialization: &mut PreparedEffectLoopMaterialization,
) -> Result<(), NativeLocalCallEntryRefusal> {
    let Some(state) = process.native_local_call.active.as_ref() else {
        return Err(NativeLocalCallEntryRefusal::Stale);
    };
    if receipt.ordinal != materialization.ordinal
        || !prepared_effect_loop_physical_frame_matches(
            process,
            request,
            materialization.from_frame,
        )
        || state.frame_words
            != prepared_effect_loop_frame_slots(materialization.from_frame)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?
    {
        return Err(NativeLocalCallEntryRefusal::Stale);
    }

    if materialization.from_frame == FrameState::NoFrame
        && materialization.to_frame != FrameState::NoFrame
    {
        let slots = usize::from(
            prepared_effect_loop_frame_slots(materialization.to_frame)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?,
        );
        process.open_y_frame(slots);
        process
            .native_local_call
            .active
            .as_mut()
            .expect("validated prepared-effect owner remains present")
            .frame_words =
            u16::try_from(slots).map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
    }

    for movement in &materialization.root_moves {
        process
            .copy_resident_register_word(movement.source, movement.destination)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
    }
    for write in &materialization.immediate_writes {
        let word = prepared_effect_loop_immediate_word(
            process,
            terms,
            request,
            plan,
            write.value,
            receipt.counter,
        )
        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        process
            .write_process_word(write.destination, word)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
    }

    process
        .write_process_word(materialization.scratch, process.nil_word)
        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;

    if materialization.close_atomic_tail_frame {
        let deallocate = plan
            .sites()
            .get(
                usize::try_from(plan.shape().deallocate)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .filter(|site| site.ordinal == plan.shape().deallocate)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if !request
            .owner
            .module()
            .is_source_atomic_tail_call_deallocation(deallocate.source.offset.index())
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let slots = usize::from(plan.shape().frame_slots);
        let complete_tail = process.y_stack.len() == process.y_top;
        process.retire_atomic_tail_y_slots(slots);
        process.y_top = process.y_top.saturating_sub(slots);
        if !complete_tail {
            process.scrub_unrestorable_y_tail();
        }
        process.shrink_stack_words(slots.saturating_add(1));
        process
            .native_local_call
            .active
            .as_mut()
            .expect("validated prepared-effect owner remains present")
            .frame_words = 0;
    }

    if !prepared_effect_loop_physical_frame_matches(process, request, materialization.to_frame) {
        return Err(NativeLocalCallEntryRefusal::Publication);
    }
    Ok(())
}

#[cfg(feature = "prepared-effect-loop-jit")]
impl<'loan, 'dispatch, 'heap> NativeLocalCallContextLoan<'loan, 'dispatch, 'heap> {
    /// Bind one complete source plan to this exact original callable loan.
    ///
    /// The immutable compiler binding is built once, before the callback can
    /// execute effects. The callback cannot retain it beyond this owner loan.
    #[doc(hidden)]
    pub fn with_prepared_effect_loop_plan<'scope, 'plan, R>(
        &'scope mut self,
        plan: &'plan dreamvm_native_statepoint::PreparedEffectLoopPlan,
        expected_bif: BifRef,
        callback: impl FnOnce(
            &mut NativePreparedEffectLoopLoan<'scope, 'loan, 'dispatch, 'heap, 'plan>,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        use dreamvm_ir::Register;

        let request = self.request;
        if request.entry_mode != NativeLocalCallEntryMode::PreparedEffectLoop
            || request.return_resume
            || request.arity != plan.shape().arity
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let module = request.owner.module();
        let binding = plan
            .execution()
            .bind(module)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let shape = plan.shape();
        let source = plan.execution().source;
        let Some(entry_ip) = module.label_offsets.get(&source.entry).copied() else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if binding.function().entry != source.entry
            || binding.function().arity != shape.arity
            || module.semantic_identity() != source.module
            || entry_ip != request.entry_ip
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let target = plan.call_target();
        let effect_site = plan
            .sites()
            .get(
                usize::try_from(shape.effect_call)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .filter(|site| site.ordinal == shape.effect_call)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let effect_instruction = binding
            .resolve_instruction(effect_site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let Instruction::CallExt { arity, dest } = effect_instruction else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if target.source() != effect_site.source
            || target.module() != "counters"
            || target.function() != "add"
            || target.arity() != 3
            || *arity != target.arity()
            || dest.arity != target.arity()
            || dest.bif_ref() != Some(expected_bif)
            || !self
                .dispatcher
                .bif_table
                .is_selected_counters_add(expected_bif)
            || self
                .dispatcher
                .bif_table
                .selected_nonreplayable_fixed_return_atom(expected_bif)
                .is_none_or(|atom| atom.as_str() != "ok")
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let resource = plan.resource_root_recipe();
        let successor = match effect_site.success {
            Some(dreamvm_native_statepoint::PreparedEffectLoopTarget::Site(ordinal)) => plan
                .sites()
                .get(ordinal as usize)
                .filter(|site| site.ordinal == ordinal)
                .copied()
                .ok_or(NativeLocalCallEntryRefusal::Publication)?,
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        let tail = plan
            .sites()
            .get(shape.backedge as usize)
            .filter(|site| site.ordinal == shape.backedge)
            .copied()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if resource.tail_argument >= 32
            || effect_site.source.offset.index().checked_add(1)
                != Some(successor.source.offset.index())
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        if resource.argument != shape.resource_argument
            || resource.tail_argument != shape.resource_argument
            || resource.call_frame != effect_site.pre_frame
            || resource.after_call_frame != successor.pre_frame
            || resource.before_call_registers == 0
            || resource.after_call_registers == 0
            || resource.before_tail_registers == 0
            || resource.before_tail_registers & (1u32 << resource.tail_argument) == 0
            || successor.registers_before.value(Register::X(0))
                != Some(dreamvm_native_statepoint::PreparedEffectLoopValue::EffectResult)
            || tail
                .registers_before
                .value(Register::X(resource.tail_argument))
                != Some(
                    dreamvm_native_statepoint::PreparedEffectLoopValue::Argument(resource.argument),
                )
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        for (mask, site) in [
            (resource.before_call_registers, effect_site),
            (resource.after_call_registers, &successor),
            (resource.before_tail_registers, &tail),
        ] {
            for (bit, register) in prepared_effect_loop_registers().enumerate() {
                if mask & (1u32 << bit) != 0
                    && site.registers_before.value(register)
                        != Some(
                            dreamvm_native_statepoint::PreparedEffectLoopValue::Argument(
                                resource.argument,
                            ),
                        )
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
        }

        let initial_steps = self.dispatcher.slot_steps;
        let owner_matches = self.with_process(|process| {
            process
                .native_local_call
                .active
                .as_ref()
                .is_some_and(|state| {
                    state.generation == request.generation
                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        && state.source.function == source
                        && state.paid.is_none()
                })
        })?;
        if !owner_matches {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }

        let mut bound = NativePreparedEffectLoopLoan {
            original: self,
            plan,
            binding,
            last_published_steps: initial_steps,
            materialized_ordinal: plan.entry(),
            gc_live: None,
            gc_live_initialized: false,
        };
        Ok(callback(&mut bound))
    }
}

#[cfg(feature = "prepared-effect-loop-jit")]
impl<'scope, 'loan, 'dispatch, 'heap, 'plan>
    NativePreparedEffectLoopLoan<'scope, 'loan, 'dispatch, 'heap, 'plan>
{
    /// Exact source plan bound once to the original callable.
    pub fn plan(&self) -> &'plan dreamvm_native_statepoint::PreparedEffectLoopPlan {
        self.plan
    }

    fn site(
        &self,
        ordinal: u32,
    ) -> Result<&'plan dreamvm_native_statepoint::PreparedEffectLoopSite, NativeLocalCallEntryRefusal>
    {
        self.plan
            .sites()
            .get(usize::try_from(ordinal).map_err(|_| NativeLocalCallEntryRefusal::Publication)?)
            .filter(|site| site.ordinal == ordinal)
            .ok_or(NativeLocalCallEntryRefusal::Publication)
    }

    fn successor(
        &self,
        site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    ) -> Result<&'plan dreamvm_native_statepoint::PreparedEffectLoopSite, NativeLocalCallEntryRefusal>
    {
        let Some(dreamvm_native_statepoint::PreparedEffectLoopTarget::Site(ordinal)) = site.success
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        self.site(ordinal)
    }

    fn validate_receipt_live(
        &mut self,
        kind: NativePreparedEffectLoopCalloutKind,
        site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
        receipt: NativePreparedEffectLoopSourceReceipt,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if !self.gc_live_initialized {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if kind == NativePreparedEffectLoopCalloutKind::AllocateMiss {
            let instruction = self
                .binding
                .resolve_instruction(site.source)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let Instruction::Allocate { live, .. } = instruction else {
                return Err(NativeLocalCallEntryRefusal::Publication);
            };
            if receipt.gc_live != Some(*live) {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            self.gc_live = Some(*live);
            return Ok(());
        }
        if receipt.gc_live == self.gc_live {
            return Ok(());
        }
        // The successful virtual Allocate has no owner callback. Its exact
        // `live` value becomes visible at the first subsequent owner boundary.
        let allocate = self.site(self.plan.shape().allocate)?;
        let instruction = self
            .binding
            .resolve_instruction(allocate.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if let Instruction::Allocate { live, .. } = instruction
            && site.ordinal > allocate.ordinal
            && site.ordinal <= self.plan.shape().effect_call
            && site.pre_frame == (FrameState::Open { slots: 2 })
            && receipt.gc_live == Some(*live)
        {
            self.gc_live = Some(*live);
            return Ok(());
        }
        Err(NativeLocalCallEntryRefusal::Publication)
    }

    /// Validate and reserve a source-role materialization before publishing
    /// the paid source into the original Dispatcher.
    fn prepare_materialization(
        &mut self,
        receipt: NativePreparedEffectLoopSourceReceipt,
        site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
    ) -> Result<PreparedEffectLoopMaterialization, NativeLocalCallEntryRefusal> {
        let plan = self.plan;
        let from_ordinal = self.materialized_ordinal;
        let current_site = plan
            .sites()
            .get(
                usize::try_from(from_ordinal)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .filter(|current| current.ordinal == from_ordinal)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let published_steps = self.last_published_steps;
        if self.original.dispatcher.slot_steps != published_steps {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let request = self.original.request;
        self.original.with_term_context(|process, terms| {
            prepare_prepared_effect_loop_materialization(
                process,
                terms,
                request,
                plan,
                current_site,
                site,
                receipt,
                published_steps,
            )
        })?
    }

    /// Apply a previously validated role/frame update using only Process-owned
    /// roots. The temporary plan contains register coordinates and roles, no
    /// BEAM words.
    fn apply_materialization(
        &mut self,
        receipt: NativePreparedEffectLoopSourceReceipt,
        mut materialization: PreparedEffectLoopMaterialization,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let plan = self.plan;
        let request = self.original.request;
        self.original.with_term_context(|process, terms| {
            apply_prepared_effect_loop_materialization(
                process,
                terms,
                request,
                plan,
                receipt,
                &mut materialization,
            )
        })??;
        self.materialized_ordinal = materialization.ordinal;
        Ok(())
    }

    fn refreshed_receipt(
        &mut self,
        site: &dreamvm_native_statepoint::PreparedEffectLoopSite,
        counter: i64,
    ) -> Result<NativePreparedEffectLoopEntryReceipt, NativeLocalCallEntryRefusal> {
        if !(dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX).contains(&counter)
            || self.materialized_ordinal != site.ordinal
            || self.original.dispatcher.slot_steps != self.last_published_steps
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (fcalls, gc_live, valid) =
            self.original.with_process_state(|process, request, _| {
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                let valid = process.ip == site.source.offset.index()
                    && state.generation == request.generation
                    && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    && state.source.function == site.source.function
                    && state.paid.is_none()
                    && prepared_effect_loop_physical_frame_matches(
                        process,
                        request,
                        site.pre_frame,
                    );
                Ok((process.fcalls, process.gc_live_hint, valid))
            })??;
        if !valid {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        self.gc_live = gc_live;
        self.gc_live_initialized = true;
        let capacity = self.capacity_snapshot()?;
        Ok(NativePreparedEffectLoopEntryReceipt {
            ordinal: site.ordinal,
            counter,
            fcalls,
            slot_steps: self.original.dispatcher.slot_steps,
            gc_live,
            frame: site.pre_frame,
            capacity,
            yield_enabled: self.original.dispatcher.preemptible,
        })
    }

    /// Execute one exact generated owner boundary under the original Dispatcher.
    ///
    /// All source targets come from the immutable plan bound at entry. A
    /// refusal before publication leaves ordinary bytecode authoritative. Any
    /// failure after publication is terminal and must never replay a completed
    /// BIF effect.
    #[doc(hidden)]
    pub fn dispatch_callout(
        &mut self,
        kind: NativePreparedEffectLoopCalloutKind,
        receipt: NativePreparedEffectLoopSourceReceipt,
        effect_scope: &mut NativePreparedCountersAddScope<'_>,
    ) -> Result<NativePreparedEffectLoopCalloutOutcome, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::{
            PreparedEffectLoopOperation as Operation, TermControlOperation,
        };

        let site = self.site(receipt.ordinal)?;
        let expected_operation = match kind {
            NativePreparedEffectLoopCalloutKind::Effect => {
                receipt.ordinal == self.plan.shape().effect_call
                    && site.operation == Operation::CallExt
            }
            NativePreparedEffectLoopCalloutKind::AllocateMiss => {
                receipt.ordinal == self.plan.shape().allocate
                    && site.operation == Operation::Allocate
            }
            NativePreparedEffectLoopCalloutKind::TailTransfer => {
                receipt.ordinal == self.plan.shape().backedge
                    && site.operation == Operation::CallOnly
            }
            NativePreparedEffectLoopCalloutKind::BeforeInstruction
            | NativePreparedEffectLoopCalloutKind::BudgetYield => true,
        };
        if !expected_operation {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        if kind == NativePreparedEffectLoopCalloutKind::BudgetYield
            && !(self.original.dispatcher.preemptible
                && LatencyPolicy::ALLOW_PREEMPTION
                && (LatencyPolicy::should_yield(receipt.fcalls)
                    || receipt.slot_steps_after >= SLOT_STEP_CAP
                    || dreamvm_gc::young_alloc_pressure()))
        {
            return Ok(NativePreparedEffectLoopCalloutOutcome::Declined);
        }
        self.validate_receipt_live(kind, site, receipt)?;
        let successor = match kind {
            NativePreparedEffectLoopCalloutKind::Effect
            | NativePreparedEffectLoopCalloutKind::AllocateMiss => Some(self.successor(site)?),
            NativePreparedEffectLoopCalloutKind::TailTransfer => {
                Some(self.site(self.plan.entry())?)
            }
            NativePreparedEffectLoopCalloutKind::BeforeInstruction
            | NativePreparedEffectLoopCalloutKind::BudgetYield => None,
        };

        // These exits leave generated execution before the source operation.
        // Retire the capability before the source's roots can be rewritten.
        if matches!(
            kind,
            NativePreparedEffectLoopCalloutKind::BeforeInstruction
                | NativePreparedEffectLoopCalloutKind::BudgetYield
        ) {
            effect_scope.retire();
        }
        let retire_before_allocate = kind == NativePreparedEffectLoopCalloutKind::AllocateMiss
            && self.original.dispatcher.preemptible;
        if retire_before_allocate {
            // The canonical Allocate refusal returns a same-source Yield from
            // inside its dispatcher operation. Retire first so no capability
            // spans that scheduler-visible boundary.
            effect_scope.retire();
        }

        let materialization = match self.prepare_materialization(receipt, site) {
            Ok(materialization) => materialization,
            Err(_) => return Ok(NativePreparedEffectLoopCalloutOutcome::Declined),
        };
        if self.publish_source(receipt).is_err() {
            return Ok(NativePreparedEffectLoopCalloutOutcome::Declined);
        }
        if self
            .apply_materialization(receipt, materialization)
            .is_err()
        {
            effect_scope.retire();
            return Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
        }

        match kind {
            NativePreparedEffectLoopCalloutKind::Effect => {
                let successor = successor.expect("effect callout has a sealed successor");
                let success_ip = successor.source.offset.index();
                let outcome = match self.original.dispatch_prepared_call_ext(
                    site.source,
                    success_ip,
                    receipt.paid_debit,
                    effect_scope,
                ) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        effect_scope.retire();
                        return Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
                    }
                };
                match outcome {
                    NativePreparedCallExtOutcome::PreparedCompleted { next_ip }
                        if next_ip == success_ip =>
                    {
                        self.materialized_ordinal = successor.ordinal;
                        match self.refreshed_receipt(successor, receipt.counter) {
                            Ok(refreshed) => Ok(NativePreparedEffectLoopCalloutOutcome::Continue {
                                next_ip,
                                refreshed,
                            }),
                            Err(_) => {
                                effect_scope.retire();
                                Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                            }
                        }
                    }
                    NativePreparedCallExtOutcome::PreparedCompleted { .. } => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                    }
                    NativePreparedCallExtOutcome::Completed { next_ip } => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Completed { next_ip })
                    }
                    NativePreparedCallExtOutcome::Handoff { pending } => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Handoff { pending })
                    }
                    NativePreparedCallExtOutcome::Pending(error) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Pending(error))
                    }
                }
            }
            NativePreparedEffectLoopCalloutKind::AllocateMiss => {
                let successor = successor.expect("Allocate miss has a sealed successor");
                let success_ip = successor.source.offset.index();
                let operation = self.original.dispatch_term_operation(
                    site.source,
                    receipt.paid_debit,
                    TermControlOperation::Allocate,
                    Some(success_ip),
                    None,
                );
                match operation {
                    Ok(NativeTermOperationDispatchOutcome::Completed { next_ip })
                        if next_ip == success_ip =>
                    {
                        self.materialized_ordinal = successor.ordinal;
                        if retire_before_allocate {
                            return Ok(NativePreparedEffectLoopCalloutOutcome::Completed {
                                next_ip,
                            });
                        }
                        match self.refreshed_receipt(successor, receipt.counter) {
                            Ok(refreshed) => Ok(NativePreparedEffectLoopCalloutOutcome::Continue {
                                next_ip,
                                refreshed,
                            }),
                            Err(_) => {
                                effect_scope.retire();
                                Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                            }
                        }
                    }
                    Ok(NativeTermOperationDispatchOutcome::Pending(InterpError::Yielded {
                        ..
                    })) => {
                        effect_scope.retire();
                        let process = &mut *self.original.dispatcher.process;
                        let request = self.original.request;
                        let yielded = process.ip == site.source.offset.index()
                            && process.fcalls == receipt.fcalls
                            && process.gc_live_hint == receipt.gc_live
                            && prepared_effect_loop_physical_frame_matches(
                                process,
                                request,
                                site.pre_frame,
                            )
                            && process
                                .native_local_call
                                .active
                                .as_ref()
                                .is_some_and(|state| {
                                    state.generation == request.generation
                                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                                        && state.source == site.source
                                        && state.paid == Some(receipt.paid_debit)
                                });
                        if yielded {
                            process.native_local_call.active = None;
                            self.original.dispatcher.slot_steps = receipt.slot_steps_after;
                            self.last_published_steps = receipt.slot_steps_after;
                            Ok(NativePreparedEffectLoopCalloutOutcome::BudgetYield)
                        } else {
                            Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                        }
                    }
                    Ok(NativeTermOperationDispatchOutcome::Pending(error)) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Pending(error))
                    }
                    Ok(NativeTermOperationDispatchOutcome::Handoff { pending }) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Handoff { pending })
                    }
                    Ok(NativeTermOperationDispatchOutcome::Completed { .. })
                    | Ok(NativeTermOperationDispatchOutcome::Declined)
                    | Err(_) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                    }
                }
            }
            NativePreparedEffectLoopCalloutKind::TailTransfer => {
                let entry = successor.expect("tail transfer returns to the sealed entry");
                let entry_ip = entry.source.offset.index();
                match self.original.dispatch_term_operation(
                    site.source,
                    receipt.paid_debit,
                    TermControlOperation::CallOnly,
                    Some(entry_ip),
                    None,
                ) {
                    Ok(NativeTermOperationDispatchOutcome::Completed { next_ip })
                        if next_ip == entry_ip =>
                    {
                        self.materialized_ordinal = entry.ordinal;
                        match self.refreshed_receipt(entry, receipt.counter) {
                            Ok(refreshed) => Ok(NativePreparedEffectLoopCalloutOutcome::Continue {
                                next_ip,
                                refreshed,
                            }),
                            Err(_) => {
                                effect_scope.retire();
                                Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                            }
                        }
                    }
                    Ok(NativeTermOperationDispatchOutcome::Pending(error)) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Pending(error))
                    }
                    Ok(NativeTermOperationDispatchOutcome::Handoff { pending }) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::Handoff { pending })
                    }
                    Ok(NativeTermOperationDispatchOutcome::Completed { .. })
                    | Ok(NativeTermOperationDispatchOutcome::Declined)
                    | Err(_) => {
                        effect_scope.retire();
                        Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure)
                    }
                }
            }
            NativePreparedEffectLoopCalloutKind::BeforeInstruction => {
                self.original.dispatcher.slot_steps = receipt.slot_steps_before;
                self.last_published_steps = receipt.slot_steps_before;
                Ok(NativePreparedEffectLoopCalloutOutcome::BeforeInstruction)
            }
            NativePreparedEffectLoopCalloutKind::BudgetYield => {
                let result = self.original.publish_budget_yield(site.source, receipt);
                match result {
                    Ok(Ok(())) => Ok(NativePreparedEffectLoopCalloutOutcome::BudgetYield),
                    Ok(Err(error)) => Ok(NativePreparedEffectLoopCalloutOutcome::Pending(error)),
                    Err(_) => Ok(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure),
                }
            }
        }
    }

    /// Capture the original scalar entry, frame, and capacity facts.
    ///
    /// # Errors
    ///
    /// Refuse stale owner or source state, a missing scalar argument, or
    /// incompatible frame and capacity facts.
    pub fn entry_receipt(
        &mut self,
    ) -> Result<NativePreparedEffectLoopEntryReceipt, NativeLocalCallEntryRefusal> {
        use dreamvm_ir::Register;
        let shape = self.plan.shape();
        let entry_site = self
            .plan
            .sites()
            .get(
                usize::try_from(self.plan.entry())
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .filter(|site| site.ordinal == self.plan.entry())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if entry_site.pre_frame != FrameState::NoFrame
            || entry_site
                .registers_before
                .value(Register::X(shape.count_argument))
                != Some(
                    dreamvm_native_statepoint::PreparedEffectLoopValue::Argument(
                        shape.count_argument,
                    ),
                )
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let (fcalls, gc_live, at_entry) =
            self.original
                .with_process_state(|process, request, published| {
                    let Some(state) = process.native_local_call.active.as_ref() else {
                        return Err(NativeLocalCallEntryRefusal::Stale);
                    };
                    let valid = !*published
                        && process.ip == request.entry_ip
                        && state.generation == request.generation
                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        && state.source.function == self.plan.execution().source
                        && state.paid.is_none()
                        && state.frame_words == 0
                        && process.y_top == state.base_y
                        && process.stack_words == state.base_words;
                    Ok((process.fcalls, process.gc_live_hint, valid))
                })??;
        if !at_entry {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }

        let count_register = Register::X(shape.count_argument);
        let counter = self.original.with_term_context(|process, terms| {
            let word = process
                .resident_process_word(count_register)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
            let value = terms
                .owner_lexical_small(word)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
            value.ok_or(NativeLocalCallEntryRefusal::Slot)
        })??;
        if !(dreamvm_term::fixnum::FIXNUM_MIN..=dreamvm_term::fixnum::FIXNUM_MAX).contains(&counter)
        {
            return Err(NativeLocalCallEntryRefusal::Slot);
        }

        self.gc_live = gc_live;
        self.gc_live_initialized = true;

        let capacity = self.capacity_snapshot()?;
        Ok(NativePreparedEffectLoopEntryReceipt {
            ordinal: self.plan.entry(),
            counter,
            fcalls,
            slot_steps: self.original.dispatcher.slot_steps,
            gc_live,
            frame: entry_site.pre_frame,
            capacity,
            yield_enabled: self.original.dispatcher.preemptible,
        })
    }

    /// Capture immutable young-capacity facts from the original slot.
    ///
    /// # Errors
    ///
    /// Refuse stale invocation state, incompatible source or frame facts,
    /// or unavailable young-capacity accounting.
    pub fn capacity_snapshot(
        &mut self,
    ) -> Result<dreamvm_term::YoungCapacitySnapshot, NativeLocalCallEntryRefusal> {
        let shape = self.plan.shape();
        self.original
            .with_process_state(|process, request, _published| {
                if request.entry_mode != NativeLocalCallEntryMode::PreparedEffectLoop
                    || request.return_resume
                    || request.arity != shape.arity
                    || self.plan.execution().source.module
                        != request.owner.module().semantic_identity()
                    || request
                        .owner
                        .module()
                        .label_offsets
                        .get(&self.plan.execution().source.entry)
                        .copied()
                        != Some(request.entry_ip)
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                let state = process
                    .native_local_call
                    .active
                    .as_ref()
                    .ok_or(NativeLocalCallEntryRefusal::Stale)?;
                let slots = usize::from(shape.frame_slots);
                let open_top = state
                    .base_y
                    .checked_add(slots)
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let open_words = state
                    .base_words
                    .checked_add(slots.saturating_add(1))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let excluded_words = if process.y_top == state.base_y
                    && process.stack_words == state.base_words
                    && state.frame_words == 0
                {
                    0
                } else if process.y_top == open_top
                    && process.stack_words == open_words
                    && usize::from(state.frame_words) == slots
                {
                    slots.saturating_add(1)
                } else {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                };
                dreamvm_gc::snapshot_young_capacity(excluded_words)
                    .ok_or(NativeLocalCallEntryRefusal::Publication)
            })?
    }

    /// Publish one exact paid source into the original Dispatcher.
    ///
    /// # Errors
    ///
    /// Refuse a stale invocation, an invalid source receipt, or mismatched
    /// instruction cost, owner, frame, or reduction state.
    ///
    /// # Panics
    ///
    /// Panic if the validated active owner disappears during publication.
    pub fn publish_source(
        &mut self,
        receipt: NativePreparedEffectLoopSourceReceipt,
    ) -> Result<&'plan dreamvm_native_statepoint::PreparedEffectLoopSite, NativeLocalCallEntryRefusal>
    {
        let site = self
            .plan
            .sites()
            .get(
                usize::try_from(receipt.ordinal)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .filter(|site| site.ordinal == receipt.ordinal)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        // The canonical Dispatcher increments source steps with saturation.
        // Keep the generated receipt identical at the u32 limit too.
        let expected_steps = receipt.slot_steps_before.saturating_add(1);
        if receipt.slot_steps_after != expected_steps || receipt.frame != site.pre_frame {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let source_ip = site.source.offset.index();
        let Some(instruction) = self.binding.resolve_instruction(site.source) else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if LatencyPolicy::cost(instruction) != receipt.paid_debit {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let previous_steps = self.last_published_steps;
        if self.original.dispatcher.slot_steps != previous_steps {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        self.original
            .with_process_state(|process, request, published| {
                if *published
                    || request.entry_mode != NativeLocalCallEntryMode::PreparedEffectLoop
                    || request.return_resume
                    || request.arity != self.plan.shape().arity
                    || self.plan.execution().source.module
                        != request.owner.module().semantic_identity()
                    || receipt.slot_steps_before < previous_steps
                    || receipt.fcalls > process.fcalls
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                if state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.source.function != site.source.function
                    || state.paid.is_some()
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }

                process.ip = source_ip;
                process.fcalls = receipt.fcalls;
                if let Some(live) = receipt.gc_live {
                    process.record_gc_live(u32::from(live));
                } else {
                    process.take_gc_live_hint();
                }
                let state = process
                    .native_local_call
                    .active
                    .as_mut()
                    .expect("validated prepared effect loop owner remains present");
                state.source = site.source;
                state.paid = Some(receipt.paid_debit);
                Ok(())
            })??;
        self.original.dispatcher.slot_steps = receipt.slot_steps_after;
        self.last_published_steps = receipt.slot_steps_after;
        Ok(site)
    }
}

/// Invocation-local counters capability and the original selected target.
///
/// The private constructor is reached only through the generative helper
/// below. The token stores no BEAM word; its canonical reference stays in the
/// original Process X/Y roots owned by the dispatcher.
#[doc(hidden)]
pub struct NativePreparedCountersAddScope<'scope> {
    expected_bif: Option<BifRef>,
    brand: dreamvm_bif_erlang::PreparedCountersAddScope<'scope>,
    prepared: Option<dreamvm_bif_erlang::PreparedCountersAddEffect<'scope>>,
    current_call_applied: bool,
}

impl NativePreparedCountersAddScope<'_> {
    /// Drop the invocation-local capability before leaving the original
    /// dispatcher loan or exposing a boundary to the scheduler.
    pub fn retire(&mut self) {
        self.prepared.take();
    }

    pub(super) fn begin_call(&mut self) {
        self.current_call_applied = false;
    }

    pub(super) fn expected_bif(&self) -> Option<BifRef> {
        self.expected_bif
    }

    #[cfg(feature = "prepared-effect-loop-jit")]
    pub(super) fn current_call_applied(&self) -> bool {
        self.current_call_applied
    }

    pub(super) fn try_apply<'call>(
        &mut self,
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> dreamvm_bif_erlang::PreparedCountersAddAttempt<'call> {
        let attempt = dreamvm_bif_erlang::try_dispatch_prepared_counters_add_effect(
            &self.brand,
            call,
            args,
            &mut self.prepared,
        );
        if matches!(
            attempt,
            dreamvm_bif_erlang::PreparedCountersAddAttempt::Applied(_)
        ) {
            self.current_call_applied = true;
        }
        attempt
    }
}

/// Run a callback inside a nonescaping prepared counters-add invocation.
///
/// The higher-ranked callback prevents the BIF capability from escaping the
/// scheduler's original dispatcher loan.
#[cfg(feature = "prepared-effect-loop-jit")]
#[doc(hidden)]
pub fn with_native_prepared_counters_add_scope<R>(
    expected_bif: BifRef,
    callback: impl for<'scope> FnOnce(&mut NativePreparedCountersAddScope<'scope>) -> R,
) -> R {
    dreamvm_bif_erlang::with_prepared_counters_add_scope(|brand| {
        let mut scope = NativePreparedCountersAddScope {
            expected_bif: Some(expected_bif),
            brand,
            prepared: None,
            current_call_applied: false,
        };
        let result = callback(&mut scope);
        scope.retire();
        result
    })
}

pub(super) enum NativeTermOperationDispatchOutcome {
    Completed { next_ip: usize },
    Handoff { pending: Option<InterpError> },
    Pending(InterpError),
    Declined,
}

pub(super) enum NativeLocalCallLexical<'loan> {
    Direct {
        workspace: &'loan mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &'loan mut bool,
        zero_charge_lexical_root_admissions: &'loan mut usize,
        lease: &'loan dreamvm_term::SchedulerTermLease,
        identity_domain: &'loan dreamvm_term::VmIdentityDomain,
    },
    Context,
}

impl ProcessImpl {
    /// Whether the original integer continuation owns a frozen native frame.
    #[doc(hidden)]
    pub fn frozen_native_integer_bank_pending(&self) -> bool {
        self.native_local_call.frozen_bank().is_some()
    }

    /// Lend the actual frozen parent records to one immutable frame observer.
    /// The active prefix remains qualified by the original native packet.
    #[doc(hidden)]
    pub fn with_frozen_native_integer_parents<R>(
        &self,
        request: &NativeLocalCallEntryRequest,
        inspect: impl FnOnce(&[dreamvm_native_statepoint::NativeIntegerParentWord], usize) -> R,
    ) -> Option<R> {
        let matches = |state: &NativeLocalCallState| {
            state.generation == request.generation && Arc::ptr_eq(&state.owner.0, &request.owner.0)
        };
        let bank = if self.native_local_call.active.as_ref().is_some_and(matches) {
            self.native_local_call.frozen_bank()
        } else {
            self.native_local_call
                .pending_external
                .iter()
                .chain(
                    self.call_stack
                        .iter()
                        .filter_map(|frame| frame.native_caller.as_ref()),
                )
                .find(|attachment| attachment.state.as_ref().is_some_and(matches))
                .and_then(|attachment| attachment.frozen_bank())
        }?;
        Some(inspect(&bank.0.parents, bank.1))
    }

    /// Match a stopped frame's actual retained bank to its original control.
    #[doc(hidden)]
    pub fn retained_native_caller_matches(
        &self,
        index: Option<usize>,
        request: &NativeLocalCallEntryRequest,
    ) -> bool {
        index
            .map_or_else(
                || self.native_local_call.pending_external.as_ref(),
                |index| {
                    self.call_stack
                        .get(index)
                        .and_then(|frame| frame.native_caller.as_ref())
                },
            )
            .is_some_and(|attachment| {
                attachment.bank.is_some()
                    && attachment.state.as_ref().is_some_and(|state| {
                        state.generation == request.generation
                            && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    })
            })
    }

    /// Inspect inert bits in the first active frozen parent for a moving-GC law.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_frozen_native_integer_parent_word(&self) -> Option<ProcessWord> {
        let (bank, parents) = self.native_local_call.frozen_bank()?;
        (parents != 0).then(|| bank.parents[0].y0)
    }

    /// Inspect the physical current Y0 and sealed frame extent for a real
    /// unwind-yield regression without projecting an interpreter frame.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_frozen_native_integer_current_y0(&self) -> Option<(u16, u8, usize, ProcessWord)> {
        let (bank, _) = self.native_local_call.frozen_bank()?;
        let state = self.native_local_call.active.as_ref()?;
        Some((
            state.frame_words,
            bank.live_y,
            state.source.offset.index(),
            bank.y[0],
        ))
    }

    /// Lend only the accepted original call under the scheduler's current scope.
    #[doc(hidden)]
    pub fn with_native_local_call_entry<'loan, 'heap, R>(
        &'loan mut self,
        request: &'loan NativeLocalCallEntryRequest,
        scope: &'loan mut dreamvm_gc::ProcessTermScope<'heap>,
        callback: impl FnOnce(NativeLocalCallLoan<'loan, 'heap>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.validate_native_local_call_entry(request)?;
        self.gates.expire_debugger_x_context();
        Ok(callback(NativeLocalCallLoan {
            process: self,
            heap: scope,
            request,
            published: false,
        }))
    }

    fn validate_native_local_call_context(
        request: &NativeLocalCallEntryRequest,
        pid: &dreamvm_term::Pid,
        process_bif_ctx: &ProcessBifCtx<'_>,
        identity_runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let identity_domain = process_bif_ctx.services.identity_domain();
        if !process_bif_ctx
            .current_process
            .as_ref()
            .is_some_and(|current| {
                current.pid == pid
                    && identity_runtime_owner.map_or_else(
                        || current.key.matches(identity_domain, pid),
                        |owner| owner.belongs_to_vm(identity_domain),
                    )
            })
            || !request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
            || !process_bif_ctx
                .resident_ops
                .identity_domain()
                .same_vm(identity_domain)
            || process_bif_ctx.term_context.is_none()
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(())
    }

    fn validate_native_local_call_entry_for_owner(
        &self,
        request: &NativeLocalCallEntryRequest,
        current_owner: &ExecutionModuleOwner,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.validate_native_local_call_holder_for_owner(request, current_owner)?;
        let state = self
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.ip != state.source.offset.index() {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(())
    }

    fn validate_native_local_call_holder_for_owner(
        &self,
        request: &NativeLocalCallEntryRequest,
        current_owner: &ExecutionModuleOwner,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let state = self
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if state.generation != request.generation
            || !request.owner.same_owner(current_owner)
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(())
    }

    fn validate_native_local_call_entry(
        &self,
        request: &NativeLocalCallEntryRequest,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.validate_native_local_call_entry_for_owner(
            request,
            self.dispatch_module
                .as_ref()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?,
        )
    }
    /// Preadmit rootless caller storage without opening an executable loan.
    ///
    /// # Errors
    /// Refuses a stale original request or unavailable singleton storage before
    /// changing the attachment. The original execution admission remains live.
    #[doc(hidden)]
    pub fn prepare_external_caller_storage(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        retirement: Box<dyn NativeExternalCallerRetirement>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.validate_native_local_call_entry(request)?;
        self.prepare_validated_external_caller_storage(retirement)
    }

    fn prepare_validated_external_caller_storage(
        &mut self,
        retirement: Box<dyn NativeExternalCallerRetirement>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if let Some(spare) = &mut self.native_local_call.external_spare {
            spare.retirement = Some(retirement);
        } else {
            self.native_local_call.external_spare = Some(
                NativeExternalCallerAttachmentBox::try_new(Some(retirement))?,
            );
        }
        Ok(())
    }
    pub(super) fn restore_native_external_caller(
        &mut self,
        mut attachment: NativeExternalCallerAttachmentBox,
        owner: &ExecutionModuleOwner,
    ) -> Option<NativeLocalCallEntryRequest> {
        let mut state = attachment.state.take()?;
        let successor = attachment.successor?;
        if !state.owner.same_owner(owner)
            || successor.offset.index() != self.ip
            || self.native_local_call.active.is_some()
        {
            return None;
        }
        state.source = successor;
        state.resume = successor.offset.index() as u64 + 1;
        #[cfg(feature = "scoped-term-control-jit")]
        if state.entry_mode == NativeLocalCallEntryMode::TermControl {
            // A returned scoped source offers one fresh Dispatcher loan.
            // Declining it must continue ordinary bytecode without reoffering.
            state.resume = 0;
        }
        state.paid = None;
        state.returned_x_clobber = true;
        let request = NativeLocalCallEntryRequest {
            owner: state.owner.shared_dispatch_borrow(),
            generation: state.generation,
            entry_ip: state.entry_ip,
            arity: state.arity,
            kind: state.kind,
            entry_mode: state.entry_mode,
            return_resume: true,
            slot_steps: 0,
        };
        if let Some(mut bank) = attachment.bank.take() {
            bank.x.fill(self.nil_word);
            bank.x[0] = self.x_regs[0];
            bank.live_x = 1;
            self.x_regs.fill(self.nil_word);
            attachment.bank = self.native_local_call.bank.replace(bank);
        }
        self.gates.note_native_state();
        self.native_local_call.active = Some(state);
        if let Some(mut retirement) = attachment.retirement.take() {
            retirement.returned();
        }
        attachment.successor = None;
        self.native_local_call.external_spare = Some(attachment);
        Some(request)
    }
    pub(super) fn retire_uncommitted_native_external_caller(
        &mut self,
        owner: Option<&ExecutionModuleOwner>,
        terminal: bool,
    ) {
        // A terminal handler may already have moved the actual owner into the
        // original saved dispatch slot. Cleanup must qualify that same owner.
        let owner = owner.or(self.dispatch_module.as_ref());
        let retain = !terminal
            && self
                .native_local_call
                .pending_external
                .as_ref()
                .and_then(|attachment| attachment.state.as_ref())
                .is_some_and(|state| {
                    let at_source = state.source.offset.index() == self.ip;
                    #[cfg(feature = "scoped-term-control-jit")]
                    let at_source = at_source
                        || (state.entry_mode == NativeLocalCallEntryMode::TermControl
                            && self
                                .native_local_call
                                .pending_external
                                .as_ref()
                                .and_then(|attachment| attachment.successor)
                                .is_some_and(|successor| successor.offset.index() == self.ip));
                    at_source && owner.is_some_and(|owner| state.owner.same_owner(owner))
                });
        if !retain {
            if self
                .native_local_call
                .pending_external
                .as_ref()
                .is_some_and(|attachment| attachment.bank.is_some())
            {
                assert!(
                    terminal,
                    "a retained caller cannot change source without committing its frame"
                );
                // The original exception/observer boundary must publish this
                // sole authority before constructing or truncating frames.
                return;
            }
            if let Some(attachment) = self.native_local_call.pending_external.take() {
                self.release_native_caller_reservation(&attachment);
                drop(attachment);
            }
        }
    }
    pub(super) fn pending_native_external_call_matches(
        &self,
        owner: &ExecutionModuleOwner,
        ip: usize,
    ) -> bool {
        self.native_local_call
            .pending_external
            .as_ref()
            .and_then(|attachment| attachment.state.as_ref())
            .is_some_and(|state| state.source.offset.index() == ip && state.owner.same_owner(owner))
    }

    /// Finish one original native external action's admission before ordinary
    /// controls can suspend its intermediate before-instruction publication.
    /// A retained receipt or provider phase already owns a completed admission
    /// attempt, so it must service those controls rather than defer again.
    #[doc(hidden)]
    pub fn has_unadmitted_native_external_call(&self) -> bool {
        self.gates.paid_call_source().is_none()
            && self
                .gates
                .resident_stateless_bif()
                .as_ref()
                .is_none_or(|holder| holder.prebody_request.is_none())
            && !self
                .parked_direct_process_bif_trap
                .as_ref()
                .is_some_and(|holder| {
                    matches!(
                        holder.stage,
                        ParkedResidentProcessBifTrapStage::BeforeBody
                            | ParkedResidentProcessBifTrapStage::Declined
                    )
                })
            && self
                .dispatch_module
                .as_ref()
                .is_some_and(|owner| self.pending_native_external_call_matches(owner, self.ip))
    }

    pub(super) fn commit_native_external_caller(
        &mut self,
        owner: &ExecutionModuleOwner,
        ip: usize,
        tail: bool,
    ) -> Option<NativeExternalCallerAttachmentBox> {
        let matches = self.pending_native_external_call_matches(owner, ip);
        if !matches {
            return None;
        }
        let mut attachment = self.native_local_call.pending_external.take();
        if let Some(attachment) = attachment.as_mut() {
            let continuation_live_y = attachment.continuation_live_y;
            let successor = attachment.successor;
            if let Some(bank) = attachment.bank.as_mut() {
                assert!(!tail, "retained external caller is non-tail");
                bank.live_y = continuation_live_y;
                for (index, word) in bank.y.iter_mut().enumerate() {
                    if bank.live_y & (1 << index) == 0 {
                        *word = dreamvm_term::execution_word_proof().non_value();
                    }
                }
                let state = attachment.state.as_mut().expect("retained caller state");
                state.source = successor.expect("non-tail successor");
                state.paid = None;
            }
        }
        if tail {
            drop(attachment);
            None
        } else {
            attachment
        }
    }
    pub(super) fn native_instruction_already_paid(
        &self,
        ip: usize,
        owner: &ExecutionModuleOwner,
    ) -> bool {
        self.native_local_call
            .active
            .as_ref()
            .or_else(|| {
                self.native_local_call
                    .pending_external
                    .as_ref()
                    .and_then(|attachment| attachment.state.as_ref())
            })
            .is_some_and(|state| {
                state.source.offset.index() == ip
                    && state.paid.is_some()
                    && state.owner.same_owner(owner)
            })
    }
    /// Retire a published native source after original settlement advances.
    ///
    /// The caller must have ended the native continuation. A same-IP service
    /// or retry in the same execution owner retains the exact paid source.
    #[doc(hidden)]
    pub fn reconcile_completed_native_pending_source(&mut self) {
        #[cfg(feature = "scoped-term-control-jit")]
        if self
            .native_local_call
            .active
            .as_ref()
            .is_some_and(|state| state.entry_mode == NativeLocalCallEntryMode::TermControl)
        {
            // The Dispatcher joins the actual settled owner and successor
            // before offering a fresh scoped operation loan.
            return;
        }
        if self.native_local_call.active.as_ref().is_some_and(|state| {
            state.paid.is_some()
                && state.resume == state.source.offset.index() as u64 + 1
                && (state.source.offset.index() != self.ip
                    || self
                        .dispatch_module
                        .as_ref()
                        .is_some_and(|owner| !state.owner.same_owner(owner)))
        }) {
            self.native_local_call.active = None;
        }
    }
    /// Whether any native local-call state is published, so a per-instruction
    /// debit retirement could have something to consume.
    pub(super) fn has_native_call_state(&self) -> bool {
        self.native_local_call.active.is_some() || self.native_local_call.pending_external.is_some()
    }
    pub(super) fn consume_native_instruction_debit(
        &mut self,
        ip: usize,
        owner: &ExecutionModuleOwner,
        preserve: bool,
    ) -> ConsumedNativeInstructionDebit {
        let mut consumed = ConsumedNativeInstructionDebit {
            active: None,
            pending_external: None,
        };
        if let Some(state) = self
            .native_local_call
            .pending_external
            .as_mut()
            .and_then(|attachment| attachment.state.as_mut())
            && state.source.offset.index() == ip
        {
            let paid = state.paid.take();
            if preserve && state.owner.same_owner(owner) {
                consumed.pending_external = paid.map(|paid| (state.generation, paid));
            }
        }
        if self
            .native_local_call
            .active
            .as_ref()
            .is_some_and(|state| state.source.offset.index() == ip)
        {
            #[cfg(feature = "scoped-term-control-jit")]
            if self.native_local_call.active.as_ref().is_some_and(|state| {
                state.entry_mode == NativeLocalCallEntryMode::TermControl && state.paid.is_some()
            }) {
                // A canonical pending operation may retry at this exact source.
                // Its original debit remains consumed until actual completion.
                return consumed;
            }
            let active = self.native_local_call.active.take();
            if preserve
                && active
                    .as_ref()
                    .is_some_and(|state| state.owner.same_owner(owner))
            {
                consumed.active = active;
            }
        }
        consumed
    }
}
impl Dispatcher<'_, '_> {
    pub(super) fn retained_external_caller_requires_materialization(&self) -> bool {
        let Some(attachment) = self
            .process
            .native_local_call
            .pending_external
            .as_ref()
            .filter(|attachment| attachment.bank.is_some())
        else {
            return false;
        };
        let state = attachment.state.as_ref().expect("retained caller state");
        let epoch = self.process.code_load_epoch().load();
        let owner = self.cur_module.owner();
        let module = owner.activated_module();
        let observations = self
            .proc_ctx
            .as_ref()
            .and_then(|context| context.vm_registries)
            .is_none_or(|vm| {
                use std::sync::atomic::Ordering::Relaxed;
                vm.sessions_with_meta_patterns.load(Relaxed) != 0
                    || vm.sessions_with_call_count.load(Relaxed) != 0
                    || vm.sessions_with_call_time.load(Relaxed) != 0
                    || vm.sessions_with_call_memory.load(Relaxed) != 0
            });
        !state.owner.same_owner(owner)
            || state.source.offset.index() != self.process.ip
            || state.observed != epoch
            || !module.is_plain_user_site(self.process.ip)
            || module
                .cached_remote_target(self.process.ip, epoch)
                .is_none()
            || self.call_prebody_stop_due()
            || self.process.save_calls_depth.is_some()
            || self.process.trace_flags & dreamvm_trace::flags::TRACE_CALLS != 0
            || observations
            || dreamvm_bif_erlang::debugger::attached()
            || self.process.selected_call_trace.is_some()
            || self
                .process
                .gates
                .selected_completed_call_trace_entry()
                .is_some()
    }

    /// Resolve one exact future packet site without reading future arguments.
    /// This observes loaded current exports only and never requests loading.
    #[cfg(feature = "integer-machine-child-jit")]
    #[doc(hidden)]
    pub fn prepare_native_machine_child(
        &self,
        caller: &NativeLocalCallEntryRequest,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        source: InstructionSource,
    ) -> Option<(NativeLocalCallEntryRequest, NativeMachineChildSite)> {
        if !Arc::ptr_eq(&caller.owner.0, &self.cur_module.owner().record)
            || caller.entry_mode != NativeLocalCallEntryMode::Direct
            || self.process.native_local_call.pending_external.is_some()
            || self.process.gates.paid_call_source().is_some()
            || self.process.gates.saved_call_refresh_pending()
            || self.call_prebody_stop_due()
            || self.process.save_calls_depth.is_some()
            || self.process.selected_call_trace.is_some()
            || self
                .process
                .gates
                .selected_completed_call_trace_entry()
                .is_some()
            || dreamvm_bif_erlang::debugger::attached()
            || self.slot_steps.saturating_add(1) >= SLOT_STEP_CAP
            || dreamvm_gc::young_alloc_pressure()
        {
            return None;
        }
        let state = self.process.native_local_call.active.as_ref()?;
        if state.generation != caller.generation || !Arc::ptr_eq(&state.owner.0, &caller.owner.0) {
            return None;
        }
        let module = caller.owner.activated_module();
        if source.function.module != module.module().semantic_identity()
            || !module.is_plain_user_site(source.offset.index())
            || packet
                .sites()
                .iter()
                .filter(|site| packet.external_call(site.source()).is_some())
                .count()
                != 1
        {
            return None;
        }
        let action = packet.external_call(source)?;
        if !matches!(
            action.kind,
            dreamvm_ir::ControlFlowEdgeKind::CallReturn { .. }
        ) {
            return None;
        }
        let successor = action.target?.source();
        if successor.function != source.function
            || successor.offset.index() != source.offset.index().checked_add(1)?
        {
            return None;
        }
        let instruction = caller.owner.instructions.get(source.offset.index())?;
        let Instruction::CallExt { dest, arity } = instruction else {
            return None;
        };
        if *arity != dest.arity || !(1..=2).contains(arity) {
            return None;
        }
        let target_module = caller.owner.atom(dest.module);
        let target_function = caller.owner.atom(dest.function);
        if Self::module_may_intercept(target_module.atom().as_str())
            || self
                .bif_table
                .resolve_bif(target_module.atom(), target_function.atom(), *arity)
                .is_some()
        {
            return None;
        }
        let ctx = self.proc_ctx.as_deref()?;
        ctx.term_context?;
        let server = ctx.code_server.as_deref()?;
        // Check the original atomic tie before consulting any cached route.
        let observed = self.process.code_load_epoch().load();
        let callable = {
            let server = server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if Arc::as_ptr(server.callable_epoch()) as usize
                != self.process.code_load_epoch().atomic_addr()
            {
                return None;
            }
            server.admit_current_module(target_module.atom())?
        };
        let entry_ip = callable
            .module()
            .module()
            .resolve_exported_function(target_function.atom(), *arity)?;
        // jit_skip also records ordinary short-leaf amortization refusals.
        // Machine-child admission instead requires the exact sealed ready
        // packet and bound member; this nomination hint grants no authority.
        if callable
            .module()
            .nif_descriptors()
            .iter()
            .any(|nif| nif.name() == target_function && nif.arity() == *arity)
        {
            return None;
        }
        if callable.module().is_coverage_instrumented() {
            return None;
        }
        let commit = self.native_local_call_entry_commit(&callable, *arity, entry_ip)?;
        if commit.observed != observed {
            return None;
        }
        let debit =
            self.selected_instruction_cost(instruction, &caller.owner, source.offset.index());
        let target = ExecutionModuleOwner::callable(callable);
        let request = NativeLocalCallEntryRequest {
            owner: target.dispatch_borrow(),
            generation: self
                .process
                .native_local_call
                .next
                .unwrap_or(core::num::NonZeroU64::MIN),
            entry_ip,
            arity: *arity,
            kind: NativeLocalCallKind::Call,
            entry_mode: NativeLocalCallEntryMode::Direct,
            return_resume: false,
            slot_steps: self.slot_steps.saturating_add(1),
        };
        Some((
            request,
            NativeMachineChildSite {
                caller_generation: caller.generation,
                source,
                successor,
                commit,
                debit,
                capacity: None,
            },
        ))
    }

    /// Reserve both extents before the first child instruction can execute.
    #[cfg(feature = "integer-machine-child-jit")]
    #[doc(hidden)]
    pub fn admit_native_machine_child(
        &mut self,
        site: &mut NativeMachineChildSite,
        parent_capacity: usize,
        child_capacity: usize,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if parent_capacity > 1 << 20
            || child_capacity > 1 << 20
            || self.process.native_local_call.pending_external.is_some()
            || self.process.native_local_call.external_spare.is_none()
            || self
                .process
                .native_local_call
                .active
                .as_ref()
                .is_none_or(|state| state.generation != site.caller_generation)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let parents = parent_capacity
            .checked_add(child_capacity)
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        // Attachment holes begin after retained/debugger storage, not y_top.
        let y = self
            .process
            .y_stack
            .len()
            .checked_add(parents)
            .and_then(|n| n.checked_add(2 * INTEGER_CURRENT_Y_WORDS))
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .try_reserve_y_words(y.saturating_sub(self.process.y_stack.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .try_reserve_return_frames(
                parents
                    .checked_add(1)
                    .ok_or(NativeLocalCallEntryRefusal::Allocation)?,
            )
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .x_regs
            .try_reserve(INTEGER_RUNNING_X_WORDS.saturating_sub(self.process.x_regs.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        let spare = self
            .process
            .native_local_call
            .external_spare
            .as_mut()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if spare
            .bank
            .as_ref()
            .is_none_or(|bank| bank.parents.len() != child_capacity)
        {
            let proof = dreamvm_term::execution_word_proof();
            spare.bank = Some(
                NativeIntegerBank::try_new(child_capacity, proof.nil(), proof.non_value())
                    .ok_or(NativeLocalCallEntryRefusal::Allocation)?,
            );
        }
        site.capacity = Some((parent_capacity, child_capacity));
        Ok(())
    }

    /// Transfer one already-entered machine child without resolving or charging.
    /// Invalid entered state is a protocol incident, never an unpaid fallback.
    #[cfg(feature = "integer-machine-child-jit")]
    #[doc(hidden)]
    pub fn commit_entered_native_machine_child(
        &mut self,
        caller: &NativeLocalCallEntryRequest,
        child: &NativeLocalCallEntryRequest,
        site: NativeMachineChildSite,
        child_packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        stopped: NativeIntegerBankResume,
        status: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let (_, child_capacity) = site
            .capacity
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if state.generation != caller.generation
            || site.caller_generation != caller.generation
            || !Arc::ptr_eq(&state.owner.0, &caller.owner.0)
            || !Arc::ptr_eq(&caller.owner.0, &self.cur_module.owner().record)
            || state.source != site.successor
            || state.resume != site.successor.offset.index() as u64 + 1
            || self.process.native_local_call.pending_external.is_some()
            || self
                .process
                .native_local_call
                .next
                .unwrap_or(core::num::NonZeroU64::MIN)
                != child.generation
            || stopped.reductions != self.process.fcalls
            || stopped.observed_epoch != site.commit.observed
            || child_packet.has_external_calls()
            || !(1..=4).contains(&status)
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let parent_count = state.parents;
        let missing_y = parent_count
            .checked_add(usize::from(state.frame_words))
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let top = self
            .process
            .y_stack
            .len()
            .checked_add(missing_y)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let needed_calls = self
            .process
            .call_stack
            .len()
            .checked_add(self.process.native_local_call.retained_call_frames)
            .and_then(|count| count.checked_add(parent_count))
            .and_then(|count| count.checked_add(1))
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if top > self.process.y_stack.capacity()
            || needed_calls > self.process.call_stack.capacity()
            || stopped.parent_count > child_capacity
            || self
                .process
                .native_local_call
                .bank
                .as_ref()
                .is_none_or(|bank| !bank.frozen)
            || self
                .process
                .native_local_call
                .external_spare
                .as_ref()
                .and_then(|attachment| attachment.bank.as_ref())
                .is_none_or(|bank| {
                    bank.parents.len() != child_capacity || bank.frozen != (status != 4)
                })
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let child_site = if status == 4 {
            if stopped.source != site.commit.source
                || stopped.frame_words != 0
                || stopped.parent_count != 0
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            None
        } else {
            Some(
                child_packet
                    .verify_current_frame(
                        stopped.source,
                        INTEGER_RUNNING_X_WORDS,
                        INTEGER_CURRENT_Y_WORDS,
                    )
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
        };
        let child_words = self
            .process
            .stack_words
            .checked_add(
                stopped
                    .parent_count
                    .checked_mul(2)
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?,
            )
            .and_then(|words| words.checked_add(usize::from(stopped.frame_words)))
            .and_then(|words| {
                words.checked_add(usize::from(
                    child_site.is_some_and(|site| site.frame_open()),
                ))
            })
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let mut attachment = self
            .process
            .native_local_call
            .external_spare
            .take()
            .expect("entered child storage is preadmitted");
        let child_bank = attachment.bank.take().expect("actual stopped child bank");
        let mut parent_bank = self
            .process
            .native_local_call
            .bank
            .replace(child_bank)
            .expect("actual frozen caller bank");
        parent_bank.x.fill(self.process.nil_word);
        parent_bank.live_x = 0;
        attachment.continuation_live_y = parent_bank.live_y;
        attachment.bank = Some(parent_bank);
        attachment.state = self.process.native_local_call.active.take();
        attachment.successor = Some(site.successor);
        attachment.y_hole_start = self.process.y_stack.len();
        self.process.y_stack.resize(top, self.process.nil_word);
        self.process.y_top = top;
        self.process.native_local_call.retained_call_frames += parent_count;
        let target = ExecutionModuleOwner {
            record: Arc::clone(&child.owner.0),
        };
        let caller_owner = self.cur_module.replace(target);
        // Use the ordinary push helper so frame-derived purge and trace counters
        // remain owned by the original ReturnFrame lifecycle.
        self.process.push_return_frame(ReturnFrame {
            return_ip: site.successor.offset.index(),
            return_module: Some(caller_owner),
            caller_y_top: self.process.y_top,
            caller_stack_words: self.process.stack_words,
            return_trace: None,
            resident_ets_fold: None,
            retained_y_ceiling: 0,
            debugger_saved_x: None,
            native_caller: Some(attachment),
        });
        self.process.ip = child.entry_ip;
        self.slot_steps = child.slot_steps;
        self.process.gates.clear_paid_call_source();
        self.commit_native_local_call_entry(child, site.commit);
        if status == 4 {
            // The child's public entry refused before changing its bank. Its
            // CallExt is already paid; ordinary bytecode starts at that child.
            let bank = self
                .process
                .native_local_call
                .bank
                .as_mut()
                .expect("actual refused child bank");
            self.process.x_regs.fill(self.process.nil_word);
            self.process.x_regs[..child.arity as usize]
                .copy_from_slice(&bank.x[..child.arity as usize]);
            bank.x.fill(self.process.nil_word);
            bank.y
                .fill(dreamvm_term::execution_word_proof().non_value());
            bank.live_x = 0;
            bank.live_y = 0;
            bank.frozen = false;
            self.process.native_local_call.active = None;
            self.process.record_gc_live(child.arity);
        } else {
            let child_site = child_site.expect("stopped child source is certified");
            let state = self
                .process
                .native_local_call
                .active
                .as_mut()
                .expect("entered child owns active state");
            state.capacity = child_capacity;
            state.parents = stopped.parent_count;
            state.frame_words = stopped.frame_words;
            state.source = stopped.source;
            state.resume = stopped.source.offset.index() as u64 + 1;
            state.paid = child_site.debit().paid_reductions();
            self.process.ip = stopped.source.offset.index();
            self.process.stack_words = child_words;
        }
        self.process.gates.note_native_state();
        Ok(())
    }

    /// Qualify only an existing retained call and a warm ready integer target.
    /// No cold request, debit, frame or active entry is published here.
    #[doc(hidden)]
    pub fn prepare_ready_native_external_call(
        &self,
        caller: &NativeLocalCallEntryRequest,
    ) -> Option<(NativeLocalCallEntryRequest, NativeReadyExternalCall)> {
        let qualified = self.qualify_ready_native_external_call(caller)?;
        let target = ExecutionModuleOwner::callable(qualified.callable);
        let request = NativeLocalCallEntryRequest {
            owner: target.dispatch_borrow(),
            generation: self
                .process
                .native_local_call
                .next
                .unwrap_or(core::num::NonZeroU64::MIN),
            entry_ip: qualified.entry_ip,
            arity: qualified.arity,
            kind: NativeLocalCallKind::Call,
            entry_mode: NativeLocalCallEntryMode::Direct,
            return_resume: false,
            slot_steps: self.slot_steps.saturating_add(1),
        };
        Some((
            request,
            NativeReadyExternalCall {
                commit: qualified.commit,
                caller_generation: caller.generation,
                source: qualified.caller_source,
                capacity: None,
            },
        ))
    }

    fn qualify_ready_native_external_call(
        &self,
        caller: &NativeLocalCallEntryRequest,
    ) -> Option<QualifiedNativeExternalCall> {
        if self.retained_external_caller_requires_materialization()
            || self.process.native_local_call.active.is_some()
            || self.process.gates.paid_call_source().is_some()
            || self.process.gates.saved_call_refresh_pending()
            || self.slot_steps.saturating_add(1) >= SLOT_STEP_CAP
            || dreamvm_gc::young_alloc_pressure()
        {
            return None;
        }
        let attachment = self.process.native_local_call.pending_external.as_ref()?;
        let state = attachment.state.as_ref()?;
        if attachment.bank.is_none()
            || state.generation != caller.generation
            || !state.owner.same_owner(self.cur_module.owner())
            || state.paid.is_some()
        {
            return None;
        }
        let source = state.source;
        let owner = self.cur_module.owner().dispatch_borrow();
        let instruction = owner.instructions.get(self.process.ip)?;
        let Instruction::CallExt { dest, .. } = instruction else {
            return None;
        };
        let cost = self.selected_instruction_cost(instruction, &owner, self.process.ip);
        if self.preemptible
            && LatencyPolicy::ALLOW_PREEMPTION
            && LatencyPolicy::should_yield(self.process.fcalls.saturating_sub(cost as i32))
        {
            return None;
        }
        // This is the same existing positive cache consumed by ordinary
        // direct resolution. The sealed retained source and epoch qualify its
        // immutable MFA; a miss never resolves or warms a second route here.
        let (callable, entry_ip) = self
            .cur_module
            .owner()
            .activated_module()
            .cached_remote_target(self.process.ip, state.observed)?;
        let function_name = owner.atom(dest.function);
        if callable
            .module()
            .nif_descriptors()
            .iter()
            .any(|nif| nif.name() == function_name && nif.arity() == dest.arity)
        {
            return None;
        }
        let (entry_mode, commit) = self.qualify_native_local_call_entry(
            &callable,
            dest.arity,
            entry_ip,
            NativeEntrySelection::ReadyInteger,
        )?;
        debug_assert_eq!(entry_mode, NativeLocalCallEntryMode::Direct);
        if commit.observed != state.observed {
            return None;
        }
        Some(QualifiedNativeExternalCall {
            callable,
            entry_ip,
            arity: dest.arity,
            caller_source: source,
            commit,
        })
    }

    /// Preadmit the actual next bank, return record and materialization slack.
    /// Capacity growth alone may survive a later qualification refusal.
    ///
    /// # Errors
    /// Refuses a stale pending source, excessive capacity or unavailable storage
    /// before the original call has an effect.
    #[doc(hidden)]
    pub fn admit_ready_native_external_call(
        &mut self,
        permit: &mut NativeReadyExternalCall,
        capacity: usize,
        retirement: Option<Box<dyn NativeExternalCallerRetirement>>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if capacity > 1 << 20
            || self.process.native_local_call.active.is_some()
            || !self
                .process
                .native_local_call
                .pending_external
                .as_ref()
                .and_then(|attachment| attachment.state.as_ref())
                .is_some_and(|state| {
                    state.generation == permit.caller_generation && state.source == permit.source
                })
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let y = self
            .process
            .y_top
            .checked_add(capacity)
            .and_then(|n| n.checked_add(INTEGER_CURRENT_Y_WORDS))
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .try_reserve_y_words(y.saturating_sub(self.process.y_stack.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .try_reserve_return_frames(
                capacity
                    .checked_add(1)
                    .ok_or(NativeLocalCallEntryRefusal::Allocation)?,
            )
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .x_regs
            .try_reserve(INTEGER_RUNNING_X_WORDS.saturating_sub(self.process.x_regs.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        if self
            .process
            .native_local_call
            .bank
            .as_ref()
            .is_none_or(|bank| bank.parents.len() != capacity)
        {
            let proof = dreamvm_term::execution_word_proof();
            let bank = NativeIntegerBank::try_new(capacity, proof.nil(), proof.non_value())
                .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
            self.process.native_local_call.bank = Some(bank);
        }
        if let Some(retirement) = retirement {
            self.process
                .prepare_validated_external_caller_storage(retirement)?;
        }
        permit.capacity = Some(capacity);
        Ok(())
    }

    /// Requalify after all candidate allocation, then commit the ordinary call
    /// and its exact original entry debit once. Refusal leaves the source unpaid.
    ///
    /// # Panics
    /// Panics if a fully qualified original call fails its observer-free commit.
    #[doc(hidden)]
    pub fn commit_ready_native_external_call(
        &mut self,
        caller: &NativeLocalCallEntryRequest,
        request: &NativeLocalCallEntryRequest,
        permit: NativeReadyExternalCall,
    ) -> bool {
        let Some(capacity) = permit.capacity else {
            return false;
        };
        let Some(current) = self.qualify_ready_native_external_call(caller) else {
            return false;
        };
        // Keep the singular candidate request and owner. The recheck observes
        // only the original next nonce, exact callable and source proof.
        if self
            .process
            .native_local_call
            .next
            .unwrap_or(core::num::NonZeroU64::MIN)
            != request.generation
            || !current.callable.observe().matches(request.callable())
            || current.entry_ip != request.entry_ip
            || current.arity != request.arity
            || request.entry_mode != NativeLocalCallEntryMode::Direct
            || request.kind != NativeLocalCallKind::Call
            || self.slot_steps.saturating_add(1) != request.slot_steps
            || caller.generation != permit.caller_generation
            || current.caller_source != permit.source
            || current.commit.source != permit.commit.source
            || current.commit.next != permit.commit.next
            || current.commit.observed != permit.commit.observed
        {
            return false;
        }
        // This is ordinary preflight's existing empty observation frontier.
        // A later publication applies to later admissions; do not rerun a
        // fallible preflight after the original source debit.
        if self.process.code_load_epoch().load() != permit.commit.observed
            || !self.selected_call_trace_is_idle()
        {
            return false;
        }
        let return_trace = None;
        #[cfg(feature = "test-observability")]
        observe_native_call_trace_frontier(
            current.caller_source,
            &mut self
                .proc_ctx
                .as_deref_mut()
                .expect("qualified call context")
                .resident_ops,
        );
        // Ordinary entry checks pending controls after trace admission. Keep
        // that same authority here before the unpaid source can commit. The
        // earlier qualification also guards the predicted post-cost budget.
        if self.call_prebody_stop_due() {
            return false;
        }
        let owner = self.cur_module.owner().dispatch_borrow();
        let instruction = &owner.instructions[self.process.ip];
        let cost = self.selected_instruction_cost(instruction, &owner, self.process.ip);
        self.process.fcalls = self.process.fcalls.saturating_sub(cost as i32);
        self.slot_steps = request.slot_steps;
        #[cfg(feature = "test-observability")]
        dispatch_observation::note_instruction();
        self.process.gates.expire_debugger_x_context();
        let target = ExecutionModuleOwner {
            record: Arc::clone(&request.owner.0),
        };
        let result = self.commit_resolved_user_module_call(
            target,
            request.entry_ip,
            request.arity,
            Some(NativeLocalCallKind::Call),
            Some((request, permit.commit, return_trace)),
        );
        assert!(
            matches!(result, Ok(DispatchStep::Continue)),
            "qualified ready user call commits without an observer service"
        );
        self.process
            .native_local_call
            .active
            .as_mut()
            .expect("committed callee")
            .capacity = capacity;
        true
    }

    pub(super) fn request_retained_external_materialization(&mut self, paid: bool) -> InterpError {
        if paid {
            *self.process.gates.paid_call_source_mut() = Some(PaidCallSource {
                owner: Arc::clone(&self.cur_module.owner().record),
                ip: self.process.ip,
            });
        }
        InterpError::SelectedTraceSemanticService {
            resume_ip: self.process.ip,
            allocation_retry: false,
        }
    }

    #[cfg(feature = "scoped-term-control-jit")]
    pub(super) fn selected_native_term_effect_resume(
        &mut self,
        ip: usize,
        fcalls: i32,
        steps: u32,
    ) -> Option<NativeLocalCallEntryRequest> {
        if self.process.native_local_call.active.is_none() {
            let settled = self
                .process
                .native_local_call
                .pending_external
                .as_ref()
                .is_some_and(|attachment| {
                    attachment.state.as_ref().is_some_and(|state| {
                        state.entry_mode == NativeLocalCallEntryMode::TermControl
                            && state.owner.same_owner(self.cur_module.owner())
                    }) && attachment
                        .successor
                        .is_some_and(|successor| successor.offset.index() == ip)
                });
            if settled {
                self.process.ip = ip;
                let attachment = self.process.native_local_call.pending_external.take()?;
                let mut request = self
                    .process
                    .restore_native_external_caller(attachment, self.cur_module.owner())?;
                request.slot_steps = steps;
                self.process.fcalls = fcalls;
                self.slot_steps = steps;
                return Some(request);
            }
        }
        let state = self.process.native_local_call.active.as_ref()?;
        if state.entry_mode != NativeLocalCallEntryMode::TermControl
            || state.resume == 0
            || (state.source.offset.index() == ip && state.paid.is_some())
        {
            return None;
        }
        let original_source_is_current = state.owner.same_owner(self.cur_module.owner())
            && state.observed == self.process.code_load_epoch().load()
            && state
                .owner
                .module()
                .function_at_ip(ip)
                .is_some_and(|function| function.entry == state.source.function.entry);
        if !original_source_is_current {
            self.process.native_local_call.active = None;
            return None;
        }
        let state = self.process.native_local_call.active.as_mut()?;
        state.source.offset = InstructionOffset::new(ip);
        state.paid = None;
        // Reuse fresh admission's one-use decline cleanup. No source can
        // nominate repeatedly if its exact provider or frame loan declines.
        state.resume = 0;
        self.process.ip = ip;
        self.process.fcalls = fcalls;
        self.slot_steps = steps;
        Some(NativeLocalCallEntryRequest {
            owner: state.owner.shared_dispatch_borrow(),
            generation: state.generation,
            entry_ip: state.entry_ip,
            arity: state.arity,
            kind: state.kind,
            entry_mode: state.entry_mode,
            return_resume: false,
            slot_steps: steps,
        })
    }

    pub(super) fn native_term_call_only_entry_is_current(
        &self,
        arity: u32,
        entry_ip: usize,
    ) -> bool {
        let Some(source_ip) = self.process.ip.checked_sub(1) else {
            return false;
        };
        let Some(previous) = self.cur_module.instructions.get(source_ip) else {
            return false;
        };
        let Instruction::Deallocate { .. } = previous else {
            return false;
        };
        if !self
            .cur_module
            .is_source_atomic_tail_call_deallocation(source_ip)
        {
            return false;
        }
        let Some(function) = self.cur_module.function_at_ip(entry_ip) else {
            return false;
        };
        let Some(state) = self.process.native_local_call.active.as_ref() else {
            return false;
        };
        let source = self.process.ip;
        let Some(instruction) = self.cur_module.instructions.get(source) else {
            return false;
        };
        let debit = LatencyPolicy::cost(instruction);
        let entry_mode_matches = match state.entry_mode {
            NativeLocalCallEntryMode::Direct => false,
            NativeLocalCallEntryMode::TermControl => true,
            #[cfg(feature = "prepared-effect-loop-jit")]
            NativeLocalCallEntryMode::PreparedEffectLoop => true,
        };
        entry_mode_matches
            && state.entry_ip == entry_ip
            && state.arity == arity
            && self.cur_module.label_offsets.get(&function.entry).copied() == Some(entry_ip)
            && function.arity == arity
            && state.source.offset.index() == source
            && state.paid == Some(debit)
            && state.owner.same_owner(self.cur_module.owner())
            && state.base_y == self.process.y_top
            && state.base_words == self.process.stack_words
            && state.base_calls == self.process.call_stack.len()
    }

    #[allow(
        clippy::result_large_err,
        reason = "dispatch returns the original move-only interpreter request without a fallible allocation"
    )]
    pub(super) fn selected_native_local_call_entry(
        &mut self,
        arity: u32,
        target_ip: usize,
        kind: NativeLocalCallKind,
    ) -> Result<DispatchStep, InterpError> {
        // The original call has already committed its callee and frame.
        if self.process.release_saved_call_refresh() {
            return Err(InterpError::Yielded {
                resume_ip: target_ip,
            });
        }
        let Some(entry) =
            self.prepare_native_local_call_entry(self.cur_module.owner(), arity, target_ip, kind)
        else {
            return Ok(DispatchStep::Continue);
        };
        let PreparedNativeLocalCallEntry { request, commit } = entry;
        self.commit_native_local_call_entry(&request, commit);
        Err(InterpError::NativeLocalCallEntryRequested(request))
    }

    fn prepare_native_local_call_entry(
        &self,
        target: &ExecutionModuleOwner,
        arity: u32,
        target_ip: usize,
        kind: NativeLocalCallKind,
    ) -> Option<PreparedNativeLocalCallEntry> {
        let ExecutionModuleOwnerKind::Callable(callable) = &target.record.kind else {
            return None;
        };
        let (entry_mode, commit) = self.qualify_native_local_call_entry(
            callable,
            arity,
            target_ip,
            NativeEntrySelection::Nominate,
        )?;
        Some(PreparedNativeLocalCallEntry {
            request: NativeLocalCallEntryRequest {
                owner: target.dispatch_borrow(),
                generation: self
                    .process
                    .native_local_call
                    .next
                    .unwrap_or(core::num::NonZeroU64::MIN),
                entry_ip: target_ip,
                arity,
                kind,
                entry_mode,
                return_resume: false,
                slot_steps: 0,
            },
            commit,
        })
    }

    // Shared entry eligibility returns proof only. Rechecking a ready candidate
    // never constructs another request or dispatch-owner wrapper.
    fn qualify_native_local_call_entry(
        &self,
        callable: &CallableGenerationLease,
        arity: u32,
        target_ip: usize,
        selection: NativeEntrySelection,
    ) -> Option<(NativeLocalCallEntryMode, NativeLocalCallEntryCommit)> {
        let owner = callable.module().module();
        if callable.module().is_coverage_instrumented() {
            return None;
        }
        let ctx = self.proc_ctx.as_deref()?;
        let probe = ctx.native_local_entry_probe?;
        #[cfg(feature = "prepared-effect-loop-jit")]
        let prepared_effect_ready = {
            let function = owner.function_at_ip(target_ip)?;
            if function.arity != arity {
                return None;
            }
            selection == NativeEntrySelection::Nominate
                && probe.should_nominate_prepared_effect_loop(
                    callable,
                    target_ip,
                    arity,
                    self.bif_table,
                )
        };
        #[cfg(not(feature = "prepared-effect-loop-jit"))]
        let prepared_effect_ready = false;

        #[cfg(feature = "scoped-term-control-jit")]
        let term_ready = if prepared_effect_ready {
            false
        } else {
            let function = owner.function_at_ip(target_ip)?;
            if function.arity != arity {
                return None;
            }
            // A cold request never grants entry into the general term product.
            selection == NativeEntrySelection::Nominate
                && probe.should_nominate_term_control(callable, target_ip, arity, self.bif_table)
        };
        #[cfg(not(feature = "scoped-term-control-jit"))]
        let term_ready = false;
        let context_ready = prepared_effect_ready || term_ready;
        if !context_ready && owner.jit_skip_get(target_ip) {
            return None;
        }
        let mut needs_word_transport = false;
        if !context_ready {
            // With term control absent this retains the original integer fast
            // refusal before callable lookup or any readiness observation.
            if !(1..=2).contains(&arity) {
                return None;
            }
            ctx.term_context?;
            let proof = dreamvm_term::execution_word_proof();
            for index in 0..u16::try_from(arity).expect("the selected entry arity is bounded") {
                let Ok(word) = self.process.resident_process_word(Register::X(index)) else {
                    return None;
                };
                // This is only inert-word eligibility. The original heap loan
                // qualifies carried terms before generated execution or publication.
                match proof.classify_public(word) {
                    Ok(dreamvm_term::DecodedExecutionWord::Small(_)) => {}
                    Ok(_) => needs_word_transport = true,
                    Err(_) => return None,
                }
            }
        } else if ctx.term_context.is_none() {
            return None;
        }
        let function = owner.function_at_ip(target_ip)?;
        if function.arity != arity
            || (!context_ready
                && !match selection {
                    NativeEntrySelection::Nominate => probe.should_nominate(
                        callable,
                        target_ip,
                        arity,
                        self.bif_table,
                        needs_word_transport,
                    ),
                    NativeEntrySelection::ReadyInteger => probe.ready_integer_entry(
                        callable,
                        target_ip,
                        arity,
                        self.bif_table,
                        needs_word_transport,
                    ),
                })
        {
            return None;
        }
        let entry_mode = if prepared_effect_ready {
            #[cfg(feature = "prepared-effect-loop-jit")]
            {
                NativeLocalCallEntryMode::PreparedEffectLoop
            }
            #[cfg(not(feature = "prepared-effect-loop-jit"))]
            {
                unreachable!("prepared effect readiness is feature-gated")
            }
        } else if term_ready {
            NativeLocalCallEntryMode::TermControl
        } else {
            NativeLocalCallEntryMode::Direct
        };
        Some((
            entry_mode,
            self.native_local_call_entry_commit(callable, arity, target_ip)?,
        ))
    }

    fn native_local_call_entry_commit(
        &self,
        callable: &CallableGenerationLease,
        arity: u32,
        target_ip: usize,
    ) -> Option<NativeLocalCallEntryCommit> {
        let owner = callable.module().module();
        let function = owner.function_at_ip(target_ip)?;
        if function.arity != arity {
            return None;
        }
        // Observe the epoch before the canonical rows. A later publication
        // either appears under this read guard or invalidates the observed epoch.
        let observed = self.process.code_load_epoch().load();
        let vm = self.proc_ctx.as_deref().and_then(|ctx| ctx.vm_registries)?;
        let has_process_call_flag =
            (self.process.trace_flags & dreamvm_trace::flags::TRACE_CALLS) != 0;
        let has_independent_patterns = vm
            .sessions_with_meta_patterns
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
            || vm
                .sessions_with_call_count
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
            || vm
                .sessions_with_call_time
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
            || vm
                .sessions_with_call_memory
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0;
        if has_process_call_flag || has_independent_patterns {
            return None;
        }
        let generation = self
            .process
            .native_local_call
            .next
            .unwrap_or(core::num::NonZeroU64::MIN);
        let next = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)?;
        let source = InstructionSource {
            function: FunctionSourceIdentity {
                module: owner.semantic_identity(),
                entry: function.entry,
            },
            offset: InstructionOffset::new(target_ip),
        };
        Some(NativeLocalCallEntryCommit {
            source,
            observed,
            next,
        })
    }

    pub(super) fn commit_native_local_call_entry(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        commit: NativeLocalCallEntryCommit,
    ) {
        let NativeLocalCallEntryCommit {
            source,
            observed,
            next,
        } = commit;
        assert_eq!(
            self.process
                .native_local_call
                .next
                .unwrap_or(core::num::NonZeroU64::MIN),
            request.generation,
            "native preparation commits its original invocation generation"
        );
        self.process.native_local_call.next = Some(next);
        self.process.gates.note_native_state();
        self.process.native_local_call.active = Some(NativeLocalCallState {
            owner: request.owner.shared_dispatch_borrow(),
            generation: request.generation,
            entry_ip: request.entry_ip,
            arity: request.arity,
            kind: request.kind,
            entry_mode: request.entry_mode,
            base_y: self.process.y_top,
            base_words: self.process.stack_words,
            base_calls: self.process.call_stack.len(),
            capacity: 0,
            parents: 0,
            frame_words: 0,
            resume: 0,
            source,
            observed,
            paid: None,
            returned_x_clobber: false,
        });
    }
}
impl NativeLocalCallLoan<'_, '_> {
    /// Run one term operation through this loan's current heap context.
    ///
    /// The Direct form borrows its original heap scope to create this
    /// operation-local term view. Slot-backed term control uses the separate
    /// context loan and reborrows its existing ProcessTermContext.
    #[doc(hidden)]
    pub(super) fn with_term_context<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl, &dreamvm_process::ProcessTermContext<'_>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let terms = dreamvm_process::ProcessTermContext::new(&mut *self.heap);
        Ok(operation(self.process, &terms))
    }

    pub(super) fn with_term_lexical_context<R>(
        &mut self,
        lexical: &mut NativeLocalCallLexical<'_>,
        operation: impl FnOnce(
            &mut ProcessImpl,
            &dreamvm_process::ProcessTermContext<'_>,
            &mut PreparedLexicalSemanticWorkspace,
            &mut bool,
            &mut usize,
            &NativeLocalCallEntryRequest,
            &mut bool,
            &dreamvm_term::SchedulerTermLease,
            &dreamvm_term::VmIdentityDomain,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        match lexical {
            NativeLocalCallLexical::Direct {
                workspace,
                read_used_this_lease,
                zero_charge_lexical_root_admissions,
                lease,
                identity_domain,
            } => {
                let terms = dreamvm_process::ProcessTermContext::new(&mut *self.heap);
                Ok(operation(
                    self.process,
                    &terms,
                    workspace,
                    read_used_this_lease,
                    zero_charge_lexical_root_admissions,
                    self.request,
                    &mut self.published,
                    lease,
                    identity_domain,
                ))
            }
            NativeLocalCallLexical::Context => Err(NativeLocalCallEntryRefusal::Stale),
        }
    }

    /// Retain a warmed ordinary user caller without publishing its parents.
    /// Cold, changed, intercepted and tail targets keep ordinary publication.
    #[doc(hidden)]
    pub fn retain_integer_external_caller(
        &mut self,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        frame: NativeIntegerFrame,
        site: &IntegerRecursionBeforeInstructionSite,
        action: &ExecutionAction,
    ) -> Result<bool, NativeLocalCallEntryRefusal> {
        let module = self.request.owner.activated_module();
        let Some(Instruction::CallExt { dest, arity }) = module
            .module()
            .instructions
            .get(frame.source.offset.index())
        else {
            return Ok(false);
        };
        let arity = *arity as usize;
        let target_module = self.request.owner.atom(dest.module);
        if frame.observed_epoch != self.process.code_load_epoch().load()
            || Dispatcher::module_may_intercept(target_module.atom().as_str())
            || !module.is_plain_user_site(frame.source.offset.index())
            || module
                .cached_remote_target(
                    frame.source.offset.index(),
                    self.process.code_load_epoch().load(),
                )
                .is_none()
            || self.process.native_local_call.pending_external.is_some()
            || self.process.native_local_call.external_spare.is_none()
        {
            return Ok(false);
        }
        let successor = action
            .target
            .ok_or(NativeLocalCallEntryRefusal::Publication)?
            .source();
        if !matches!(
            action.kind,
            dreamvm_ir::ControlFlowEdgeKind::CallReturn { .. }
        ) || successor.offset.index() != frame.source.offset.index() + 1
            || action.source.source() != frame.source
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let continuation = packet
            .verify_current_frame(successor, INTEGER_RUNNING_X_WORDS, INTEGER_CURRENT_Y_WORDS)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let mut continuation_live_y = 0;
        for root in continuation.roots() {
            match root.location {
                StatepointLocation::RunningXBank { index: 0 } => {}
                StatepointLocation::ActivationWordSpill { word, .. }
                    if (word as usize) < INTEGER_CURRENT_Y_WORDS =>
                {
                    continuation_live_y |= 1 << word;
                }
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            }
        }
        let missing_y = frame.parent_count + usize::from(frame.frame_words);
        if self.process.try_reserve_y_words(missing_y).is_err()
            || self
                .process
                .try_reserve_return_frames(frame.parent_count + 1)
                .is_err()
        {
            return Ok(false);
        }
        let capacity = self
            .process
            .native_local_call
            .bank
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?
            .parents
            .len();
        // The nested activation's bank is admitted before the caller moves.
        let spare = self
            .process
            .native_local_call
            .external_spare
            .as_mut()
            .and_then(|attachment| attachment.bank.take())
            .filter(|bank| bank.parents.len() == capacity);
        let Some(mut replacement) = spare.or_else(|| {
            NativeIntegerBank::try_new(capacity, self.heap.nil(), self.heap.non_value())
        }) else {
            return Ok(false);
        };
        replacement.x.fill(self.heap.nil());
        replacement.y.fill(self.heap.non_value());
        replacement.live_x = 0;
        replacement.live_y = 0;
        replacement.frozen = false;
        self.freeze_integer_bank_before_instruction(packet, frame, site)?;
        let mut attachment = self
            .process
            .native_local_call
            .external_spare
            .take()
            .expect("caller attachment admitted before freeze");
        let mut bank = self
            .process
            .native_local_call
            .bank
            .replace(replacement)
            .expect("sealed original caller bank");
        self.process.x_regs[..arity].copy_from_slice(&bank.x[..arity]);
        self.process.record_gc_live(arity as u32);
        bank.x.fill(self.heap.nil());
        bank.live_x = 0;
        attachment.bank = Some(bank);
        attachment.state = self.process.native_local_call.active.take();
        attachment.successor = Some(successor);
        attachment.continuation_live_y = continuation_live_y;
        // Keep canonical callee Y coordinates stable. These holes contain no
        // caller values; the attachment remains their only term authority.
        attachment.y_hole_start = self.process.y_stack.len();
        let top = attachment.y_hole_start + missing_y;
        self.process.y_stack.resize(top, self.process.nil_word);
        self.process.y_top = top;
        self.process.native_local_call.retained_call_frames += frame.parent_count;
        self.process.native_local_call.pending_external = Some(attachment);
        self.process.gates.note_native_state();
        self.published = true;
        Ok(true)
    }

    /// Park control after exact ordinary before-instruction publication.
    ///
    /// # Errors
    /// Refuses absent storage, stale publication or a foreign external action.
    pub fn park_external_caller(
        &mut self,
        action: &ExecutionAction,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        use dreamvm_ir::{CallTarget, ControlFlowEdgeKind};
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let (target, tail) = match &action.kind {
            ControlFlowEdgeKind::CallReturn {
                target: CallTarget::External { target },
            } => (target, false),
            ControlFlowEdgeKind::TailTransfer {
                target: CallTarget::External { target },
            } => (target, true),
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        let module = self.request.owner.module();
        let (dest, actual_tail) = match module.instructions.get(state.source.offset.index()) {
            Some(Instruction::CallExt { dest, .. }) => (dest, false),
            Some(Instruction::CallExtOnly { dest, .. }) => (dest, true),
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        if !self.published
            || action.source.source() != state.source
            || tail != actual_tail
            || target.arity != dest.arity
            || module.atom(dest.module) != Some(&target.module)
            || module.atom(dest.function) != Some(&target.function)
            || action.source.subsite() != dreamvm_ir::InstructionSubsite::Instruction
            || (!tail
                && action.target.is_none_or(|successor| {
                    successor.offset().index() != self.process.ip + 1
                        || successor.source().function != state.source.function
                }))
            || self.process.native_local_call.pending_external.is_some()
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let mut attachment = self
            .process
            .native_local_call
            .external_spare
            .take()
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        attachment.bank = None;
        attachment.state = self.process.native_local_call.active.take();
        attachment.successor = action.target.map(|target| target.source());
        self.process.gates.note_native_state();
        self.process.native_local_call.pending_external = Some(attachment);
        Ok(())
    }
    /// Borrow the exact original callable owner during this loan.
    pub fn callable(&self) -> &CallableGenerationLease {
        self.request.callable()
    }
    /// Borrow the VM epoch until this invocation loan ends.
    ///
    /// # Panics
    ///
    /// Panics if the dispatcher has not installed this process's code epoch.
    pub fn code_epoch(&self) -> &AtomicU64 {
        self.process.code_load_epoch().as_atomic()
    }
    /// Observe only scalar retained-bank composition under the original loan.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_retained_native_integer_banks(
        &self,
    ) -> (usize, usize, usize, Option<ExecutionWord>) {
        self.process.test_retained_native_integer_banks()
    }
    /// Compare actual retained caller and active child roles inside the process.
    /// Only equality and an identity digest leave the original bank authority.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_native_integer_child_alias(&self) -> Option<(bool, u64)> {
        use std::hash::{Hash, Hasher};
        let state = self.process.native_local_call.active.as_ref()?;
        let child = self.process.native_local_call.bank.as_ref()?;
        if !child.frozen || state.parents == 0 { return None; }
        let caller = self.process.call_stack.iter().rev().find_map(|frame| {
            frame.native_caller.as_ref()?.frozen_bank().map(|(bank, _)| bank)
        })?;
        let original = caller.y.iter().enumerate()
            .find(|(index, _)| caller.live_y & (1 << index) != 0)?.1;
        let aliased = child.parents[..state.parents].iter().all(|parent| parent.y0 == *original)
            && child.y.iter().enumerate().filter(|(index, _)| child.live_y & (1 << index) != 0)
                .all(|(_, word)| word == original);
        let mut identity = std::collections::hash_map::DefaultHasher::new();
        dreamvm_term::execution_word_proof().execution_bits(*original).hash(&mut identity);
        Some((aliased, identity.finish()))
    }
    /// Compare the actual returned X0 with the restored caller's held root.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_native_integer_return_alias(&self) -> Option<bool> {
        let state = self.process.native_local_call.active.as_ref()?;
        let bank = self.process.native_local_call.bank.as_ref()?;
        if !state.returned_x_clobber || bank.live_x & 1 == 0 { return None; }
        let held = bank.y.iter().enumerate()
            .find(|(index, _)| bank.live_y & (1 << index) != 0)?.1;
        Some(bank.x[0] == *held)
    }
    /// Current original slot budget, including the accepted call debit.
    pub fn reductions(&self) -> i32 {
        self.process.fcalls
    }
    fn read(
        &mut self,
        word: ProcessWord,
    ) -> Result<NativeIntegerSlot, NativeLocalCallEntryRefusal> {
        let scope = &mut *self.heap;
        if word == scope.non_value() {
            return Ok(NativeIntegerSlot::NonValue);
        }
        scope
            .with_term_ref(word, |value| {
                if let Some(small) = value.as_small() {
                    Some(NativeIntegerSlot::Small(small))
                } else if value.is_nil() {
                    Some(NativeIntegerSlot::Nil)
                } else {
                    Some(NativeIntegerSlot::Resident(word))
                }
            })
            .map_err(|_| NativeLocalCallEntryRefusal::Slot)?
            .ok_or(NativeLocalCallEntryRefusal::Slot)
    }
    fn word(
        &mut self,
        slot: NativeIntegerSlot,
    ) -> Result<ProcessWord, NativeLocalCallEntryRefusal> {
        match slot {
            NativeIntegerSlot::Small(value) => self
                .heap
                .small(value)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot),
            NativeIntegerSlot::Resident(word) => self
                .heap
                .with_term_ref(word, |_| word)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot),
            NativeIntegerSlot::Nil => Ok(self.heap.nil()),
            NativeIntegerSlot::NonValue => Ok(self.heap.non_value()),
        }
    }
    /// Lend the process-owned bank beside only the disjoint projection inputs.
    /// The reader and machine pointers end before publication or collection.
    #[doc(hidden)]
    pub fn with_integer_bank_read_scope<R>(
        &mut self,
        callback: impl for<'reader, 'owner, 'effect> FnOnce(
            &'reader mut NativeIntegerBank,
            NativeLocalCallReader<'reader, 'owner, 'effect>,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let process = &mut *self.process;
        let bank = process
            .native_local_call
            .bank
            .as_mut()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        Ok(dreamvm_bif_erlang::with_prepared_counters_add_scope(
            |brand| {
                self.heap.with_term_read_loan(|terms| {
                    callback(
                        bank,
                        NativeLocalCallReader {
                            bif_table: &process.bif_table,
                            save_calls_depth: &process.save_calls_depth,
                            code_load_epoch: &process.code_load_epoch,
                            gates: &process.gates,
                            selected_call_trace: &process.selected_call_trace,
                            resident_lexical_semantic: &process.resident_lexical_semantic,
                            terms,
                            request: self.request,
                            binary: std::cell::RefCell::new(None),
                            forwarding_shape: std::cell::Cell::new(None),
                            fixed_counter_result: std::cell::Cell::new(None),
                            fixed_counter_atom: std::cell::RefCell::new(None),
                            counter: std::cell::RefCell::new((
                                None,
                                NativePreparedCountersAddScope {
                                    expected_bif: None,
                                    brand,
                                    prepared: None,
                                    current_call_applied: false,
                                },
                            )),
                        },
                    )
                })
            },
        ))
    }

    /// Lend disjoint original caller and preadmitted child banks together.
    /// No bank address or reader survives this callback or a machine exit.
    #[cfg(feature = "integer-machine-child-jit")]
    #[doc(hidden)]
    pub fn with_integer_machine_child_read_scope<R>(
        &mut self,
        site: &NativeMachineChildSite,
        callback: impl for<'reader, 'owner, 'effect> FnOnce(
            &'reader mut NativeIntegerBank,
            &'reader mut NativeIntegerBank,
            NativeLocalCallReader<'reader, 'owner, 'effect, P>,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let (parent_capacity, child_capacity) =
            site.capacity.ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.request.generation != site.caller_generation {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let process = &mut *self.process;
        let child = process
            .native_local_call
            .external_spare
            .as_mut()
            .and_then(|attachment| attachment.bank.as_mut())
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let bank = process
            .native_local_call
            .bank
            .as_mut()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if bank.parents.len() != parent_capacity
            || child.parents.len() != child_capacity
            || child.frozen
            || child.live_x != 0
            || child.live_y != 0
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(dreamvm_bif_erlang::with_prepared_counters_add_scope(
            |brand| {
                self.heap.with_term_read_loan(|terms| {
                    callback(
                        bank,
                        child,
                        NativeLocalCallReader {
                            bif_table: &process.bif_table,
                            save_calls_depth: &process.save_calls_depth,
                            code_load_epoch: &process.code_load_epoch,
                            gates: &process.gates,
                            selected_call_trace: &process.selected_call_trace,
                            resident_lexical_semantic: &process.resident_lexical_semantic,
                            terms,
                            request: self.request,
                            policy: core::marker::PhantomData,
                            binary: std::cell::RefCell::new(None),
                            forwarding_shape: std::cell::Cell::new(None),
                            fixed_counter_result: std::cell::Cell::new(None),
                            fixed_counter_atom: std::cell::RefCell::new(None),
                            counter: std::cell::RefCell::new((
                                None,
                                NativePreparedCountersAddScope {
                                    expected_bif: None,
                                    brand,
                                    prepared: None,
                                    current_call_applied: false,
                                },
                            )),
                        },
                    )
                })
            },
        ))
    }

    /// Inspect only inert words in the original bank after the machine and
    /// projection reader have ended. This cannot enter the heap or run a BIF.
    #[doc(hidden)]
    pub fn with_integer_bank<R>(
        &self,
        inspect: impl FnOnce(&NativeIntegerBank) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let bank = self
            .process
            .native_local_call
            .bank
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        Ok(inspect(bank))
    }

    /// Qualify current native slots against the original process heap.
    /// Fresh entry reads only arguments; resume reads the sealed site's X roots.
    /// Unused bank slots normalize to nil without projecting stale values.
    ///
    /// # Errors
    /// Rejects a stale entry or a slot that cannot be qualified against the
    /// original heap. NonValue is permitted only in uninitialized slots.
    pub fn frame(
        &mut self,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
    ) -> Result<NativeIntegerFrame, NativeLocalCallEntryRefusal> {
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let (frame_words, parent_count, source, resume, observed, returned_x_clobber) = (
            state.frame_words,
            state.parents,
            state.source,
            state.resume,
            state.observed,
            state.returned_x_clobber,
        );
        let site = if resume == 0 {
            None
        } else {
            Some(
                packet
                    .verify_current_frame(source, INTEGER_RUNNING_X_WORDS, INTEGER_CURRENT_Y_WORDS)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
        };
        let mut x = [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS];
        for (index, slot) in x.iter_mut().enumerate() {
            let required = if let Some(site) = site {
                site.roots().iter().any(|root| {
                    root.location
                        == StatepointLocation::RunningXBank {
                            index: index as u16,
                        }
                })
            } else {
                index < self.request.arity as usize
            };
            if !required || (returned_x_clobber && index != 0) {
                continue;
            }
            let word = self
                .process
                .resident_process_word(Register::X(index as u16))
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
            *slot = self.read(word)?;
        }
        let mut y = [NativeIntegerSlot::NonValue; INTEGER_CURRENT_Y_WORDS];
        for (index, slot) in y.iter_mut().enumerate().take(usize::from(frame_words)) {
            let word = self
                .process
                .resident_process_word(Register::Y(index as u16))
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
            *slot = self.read(word)?;
        }
        Ok(NativeIntegerFrame {
            x,
            y,
            frame_words,
            parent_count,
            source,
            resume,
            reductions: self.process.fcalls,
            observed_epoch: observed,
        })
    }
    /// Project one original saved parent and its separate return coordinate.
    ///
    /// # Errors
    /// Rejects a stale entry, an out-of-range parent, an invalid return
    /// coordinate or a saved slot outside the canonical integer representation.
    pub fn parent(
        &mut self,
        index: usize,
    ) -> Result<NativeIntegerParent, NativeLocalCallEntryRefusal> {
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if index >= state.parents {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let word = self.process.y_stack[state.base_y + index];
        let coordinate = self.process.call_stack[state.base_calls + index]
            .return_ip
            .checked_add(1)
            .ok_or(NativeLocalCallEntryRefusal::Publication)? as u64;
        Ok(NativeIntegerParent {
            y0: self.read(word)?,
            return_coordinate: coordinate,
        })
    }
    /// Admit stack storage before invocation, leaving original values intact.
    ///
    /// # Errors
    /// Rejects a stale entry, capacity beyond the parent bound or a failed
    /// stack storage reservation.
    ///
    /// # Panics
    /// Panics if the original entry disappears after its same-loan validation.
    pub fn prepare_parent_capacity(
        &mut self,
        capacity: usize,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if capacity > 1 << 20 {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let y = state
            .base_y
            .checked_add(capacity)
            .and_then(|value| value.checked_add(INTEGER_CURRENT_Y_WORDS))
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        let calls = state
            .base_calls
            .checked_add(capacity)
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .try_reserve_y_words(y.saturating_sub(self.process.y_stack.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .try_reserve_return_frames(calls.saturating_sub(self.process.call_stack.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .x_regs
            .try_reserve(INTEGER_RUNNING_X_WORDS.saturating_sub(self.process.x_regs.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .native_local_call
            .active
            .as_mut()
            .expect("original entry is retained")
            .capacity = capacity;
        Ok(())
    }

    /// Return the sole frozen bank's scalar continuation, if one exists.
    #[doc(hidden)]
    pub fn frozen_integer_bank_resume(&self) -> Option<NativeIntegerBankResume> {
        let bank = self.process.native_local_call.bank.as_ref()?;
        if !bank.frozen {
            return None;
        }
        let state = self.process.native_local_call.active.as_ref()?;
        Some(NativeIntegerBankResume {
            source: state.source,
            frame_words: state.frame_words,
            parent_count: state.parents,
            reductions: self.process.fcalls,
            observed_epoch: state.observed,
        })
    }

    /// Move one admitted canonical entry into the sole machine bank.
    /// The canonical slots retain authority until a sealed exit freezes it.
    #[doc(hidden)]
    pub fn initialize_integer_bank(
        &mut self,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        capacity: usize,
    ) -> Result<NativeIntegerFrame, NativeLocalCallEntryRefusal> {
        if self
            .process
            .native_local_call
            .bank
            .as_ref()
            .is_some_and(|bank| bank.frozen)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let frame = self.frame(packet)?;
        if frame.parent_count > capacity {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        self.prepare_parent_capacity(capacity)?;
        if self
            .process
            .native_local_call
            .bank
            .as_ref()
            .is_none_or(|bank| bank.parents.len() != capacity)
        {
            self.process.native_local_call.bank = Some(
                NativeIntegerBank::try_new(capacity, self.heap.nil(), self.heap.non_value())
                    .ok_or(NativeLocalCallEntryRefusal::Allocation)?,
            );
        }
        let bank = self
            .process
            .native_local_call
            .bank
            .as_mut()
            .expect("bank admitted above");
        for (word, slot) in bank.x.iter_mut().zip(frame.x) {
            *word = native_integer_word(slot)?;
        }
        for (word, slot) in bank.y.iter_mut().zip(frame.y) {
            *word = native_integer_word(slot)?;
        }
        bank.live_x = 0;
        bank.live_y = 0;
        bank.frozen = false;
        for index in 0..frame.parent_count {
            let parent = self.parent(index)?;
            self.process
                .native_local_call
                .bank
                .as_mut()
                .expect("bank admitted above")
                .parents[index] = dreamvm_native_statepoint::NativeIntegerParentWord {
                y0: native_integer_word(parent.y0)?,
                return_coordinate: parent.return_coordinate,
            };
        }
        Ok(frame)
    }
    /// Measure a validated scalar frame while this original loan stays live.
    ///
    /// The caller owns the only scratch bank and must publish it before this
    /// loan ends, any collection, handoff, or ordinary interpreter instruction.
    ///
    /// # Errors
    /// Refuses a stale entry, mismatched site, or overflowing stack extent.
    pub fn private_stack_words_before_instruction(
        &self,
        frame: &NativeIntegerFrame,
        site: &IntegerRecursionBeforeInstructionSite,
    ) -> Result<usize, NativeLocalCallEntryRefusal> {
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if frame.source != site.source()
            || frame.frame_words != site.frame_words()
            || frame.parent_count > state.capacity
            || frame.resume != frame.source.offset.index() as u64 + 1
            || frame.reductions > self.process.fcalls
            || frame.observed_epoch != state.observed
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let stack_words = state
            .base_words
            .checked_add(
                frame
                    .parent_count
                    .checked_mul(2)
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?,
            )
            .and_then(|words| words.checked_add(usize::from(frame.frame_words)))
            .and_then(|words| words.checked_add(usize::from(site.frame_open())))
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        Ok(stack_words)
    }

    /// Lend this loan's actual process and scalar heap occupancy between two
    /// generated invocations. The caller must end every reader before entry
    /// and may only perform pure readiness and budget accounting here.
    #[doc(hidden)]
    pub fn with_native_quiet_budget<R>(
        &mut self,
        run: impl FnOnce(&mut ProcessImpl, dreamvm_gc::ProcessHeapObservation) -> R,
    ) -> R {
        let heap = self.heap.observation();
        run(self.process, heap)
    }

    /// Validate an actual stopped child and retain the caller at its successor.
    /// The generated entered receipt is consumed outside this lexical loan.
    #[cfg(feature = "integer-machine-child-jit")]
    #[doc(hidden)]
    pub fn freeze_entered_native_machine_caller(
        &mut self,
        site: &NativeMachineChildSite,
        caller_packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        mut caller_frame: NativeIntegerFrame,
        child: &NativeLocalCallEntryRequest,
        child_packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        stopped: NativeIntegerBankResume,
        status: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let (_, child_capacity) = site
            .capacity
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let action = caller_packet
            .external_call(site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if self.request.generation != site.caller_generation
            || caller_frame.source != site.source
            || caller_frame.resume != site.source.offset.index() as u64 + 1
            || action.target.map(|target| target.source()) != Some(site.successor)
            || !matches!(
                action.kind,
                dreamvm_ir::ControlFlowEdgeKind::CallReturn { .. }
            )
            || stopped.observed_epoch != site.commit.observed
            || stopped.reductions != caller_frame.reductions
            || stopped.source.function.module != child.owner.module().semantic_identity()
            || stopped.parent_count > child_capacity
            || !(1..=4).contains(&status)
            || child_packet.has_external_calls()
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let mut live_x = 0u8;
        let mut live_y = 0u8;
        if status == 4 {
            if stopped.source != site.commit.source
                || stopped.parent_count != 0
                || stopped.frame_words != 0
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            live_x = (1u8 << child.arity) - 1;
        } else {
            let current = child_packet
                .verify_current_frame(
                    stopped.source,
                    INTEGER_RUNNING_X_WORDS,
                    INTEGER_CURRENT_Y_WORDS,
                )
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            if current.frame_words() != stopped.frame_words {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            for root in current.roots() {
                match root.location {
                    StatepointLocation::RunningXBank { index }
                        if usize::from(index) < INTEGER_RUNNING_X_WORDS =>
                    {
                        live_x |= 1 << index
                    }
                    StatepointLocation::ActivationWordSpill { word, .. }
                        if (word as usize) < INTEGER_CURRENT_Y_WORDS =>
                    {
                        live_y |= 1 << word
                    }
                    _ => return Err(NativeLocalCallEntryRefusal::Publication),
                }
            }
        }
        let bank = self
            .process
            .native_local_call
            .external_spare
            .as_ref()
            .and_then(|attachment| attachment.bank.as_ref())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if bank.parents.len() != child_capacity {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        child_packet
            .verify_parent_records(
                &bank.parents,
                u32::try_from(stopped.parent_count)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
                u32::try_from(child_capacity)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            )
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let (x, y) = (bank.x, bank.y);
        for (index, word) in x.into_iter().enumerate() {
            if live_x & (1 << index) != 0 {
                let slot = native_integer_slot(word)?;
                if slot == NativeIntegerSlot::NonValue {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                self.word(slot)?;
            }
        }
        for (index, word) in y.into_iter().enumerate() {
            if live_y & (1 << index) != 0 {
                let slot = native_integer_slot(word)?;
                if slot == NativeIntegerSlot::NonValue {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                self.word(slot)?;
            }
        }
        for index in 0..stopped.parent_count {
            let word = self
                .process
                .native_local_call
                .external_spare
                .as_ref()
                .and_then(|attachment| attachment.bank.as_ref())
                .unwrap()
                .parents[index]
                .y0;
            let slot = native_integer_slot(word)?;
            if slot == NativeIntegerSlot::NonValue {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            self.word(slot)?;
        }
        let bank = self
            .process
            .native_local_call
            .external_spare
            .as_mut()
            .and_then(|attachment| attachment.bank.as_mut())
            .unwrap();
        for (index, word) in bank.x.iter_mut().enumerate() {
            if live_x & (1 << index) == 0 {
                *word = self.process.nil_word;
            }
        }
        for (index, word) in bank.y.iter_mut().enumerate() {
            if live_y & (1 << index) == 0 {
                *word = self.heap.non_value();
            }
        }
        bank.live_x = live_x;
        bank.live_y = live_y;
        bank.frozen = status != 4;
        let successor = caller_packet
            .verify_current_frame(
                site.successor,
                INTEGER_RUNNING_X_WORDS,
                INTEGER_CURRENT_Y_WORDS,
            )
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        caller_frame.source = site.successor;
        caller_frame.resume = site.successor.offset.index() as u64 + 1;
        caller_frame.frame_words = successor.frame_words();
        self.freeze_integer_bank_before_instruction(caller_packet, caller_frame, successor)?;
        self.published = true;
        Ok(())
    }

    /// Transfer a sealed before-instruction frame from canonical native
    /// slots to the process bank at a real reduction boundary.
    #[doc(hidden)]
    pub fn freeze_integer_bank_before_instruction(
        &mut self,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        frame: NativeIntegerFrame,
        site: &IntegerRecursionBeforeInstructionSite,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let stack_words = self.private_stack_words_before_instruction(&frame, site)?;
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let (base_y, base_calls, capacity) = (state.base_y, state.base_calls, state.capacity);
        let mut live_x = 0u8;
        let mut live_y = 0u8;
        {
            let bank = self
                .process
                .native_local_call
                .bank
                .as_ref()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            if bank.parents.len() != capacity || frame.parent_count > bank.parents.len() {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            for (slot, word) in frame.x.iter().zip(bank.x) {
                if native_integer_word(*slot)? != word {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            for (slot, word) in frame.y.iter().zip(bank.y) {
                if native_integer_word(*slot)? != word {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            for root in site.roots() {
                let (word, mask) = match root.location {
                    StatepointLocation::RunningXBank { index }
                        if usize::from(index) < INTEGER_RUNNING_X_WORDS =>
                    {
                        (bank.x[index as usize], &mut live_x)
                    }
                    StatepointLocation::ActivationWordSpill { word, .. }
                        if (word as usize) < INTEGER_CURRENT_Y_WORDS =>
                    {
                        (bank.y[word as usize], &mut live_y)
                    }
                    _ => return Err(NativeLocalCallEntryRefusal::Publication),
                };
                if native_integer_slot(word)? == NativeIntegerSlot::NonValue {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                let index = match root.location {
                    StatepointLocation::RunningXBank { index } => usize::from(index),
                    StatepointLocation::ActivationWordSpill { word, .. } => word as usize,
                    _ => unreachable!(),
                };
                *mask |= 1u8 << index;
            }
            let capacity = u32::try_from(bank.parents.len())
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let active = u32::try_from(frame.parent_count)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let verified = packet
                .verify_parent_records(&bank.parents, active, capacity)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let module = self.request.owner.module();
            let mut actions = verified.actions();
            for parent in bank.parents.iter().take(frame.parent_count) {
                let action = actions
                    .next()
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let target = action
                    .target
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                if parent.return_coordinate != target.offset().index() as u64 + 1
                    || target.source().function.module != module.semantic_identity()
                    || action.source.source().function.module != module.semantic_identity()
                    || !matches!(
                        action.kind,
                        dreamvm_ir::ControlFlowEdgeKind::CallReturn { .. }
                    )
                    || action.source.offset().index().checked_add(1)
                        != Some(target.offset().index())
                    || !matches!(
                        module.instructions.get(action.source.offset().index()),
                        Some(Instruction::Call { .. })
                    )
                    || native_integer_slot(parent.y0)? == NativeIntegerSlot::NonValue
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            if actions.next().is_some() {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        }
        // Heap validation precedes moving the root authority. The read loan
        // above has ended, so none of these words can change while qualified.
        for index in 0..INTEGER_RUNNING_X_WORDS {
            if live_x & (1 << index) != 0 {
                let word = self.process.native_local_call.bank.as_ref().unwrap().x[index];
                self.word(native_integer_slot(word)?)?;
            }
        }
        for index in 0..INTEGER_CURRENT_Y_WORDS {
            if live_y & (1 << index) != 0 {
                let word = self.process.native_local_call.bank.as_ref().unwrap().y[index];
                self.word(native_integer_slot(word)?)?;
            }
        }
        for index in 0..frame.parent_count {
            let word = self
                .process
                .native_local_call
                .bank
                .as_ref()
                .unwrap()
                .parents[index]
                .y0;
            self.word(native_integer_slot(word)?)?;
        }
        // The frozen masks are the complete GC inventory for the current
        // banks. A later frame observer decodes both physical Y cells, so an
        // inactive cell must not retain a pre-collection heap address.
        // Likewise, an unrooted X cell is an ordinary nil after publication.
        let nil = self.process.nil_word;
        let non_value = self.heap.non_value();
        let bank = self.process.native_local_call.bank.as_mut().unwrap();
        for (index, word) in bank.x.iter_mut().enumerate() {
            if live_x & (1 << index) == 0 {
                *word = nil;
            }
        }
        for (index, word) in bank.y.iter_mut().enumerate() {
            if live_y & (1 << index) == 0 {
                *word = non_value;
            }
        }
        self.process.truncate_return_frames(base_calls);
        self.process.y_top = base_y;
        self.process.scrub_unrestorable_y_tail();
        self.process.x_regs.fill(self.process.nil_word);
        self.process.stack_words = stack_words;
        self.process.ip = frame.source.offset.index();
        self.process.fcalls = frame.reductions;
        let state = self.process.native_local_call.active.as_mut().unwrap();
        state.parents = frame.parent_count;
        state.frame_words = frame.frame_words;
        state.source = frame.source;
        state.resume = frame.resume;
        state.paid = site.debit().paid_reductions();
        state.returned_x_clobber = false;
        let bank = self.process.native_local_call.bank.as_mut().unwrap();
        bank.live_x = live_x;
        bank.live_y = live_y;
        bank.frozen = true;
        Ok(())
    }

    /// Materialize the sole bank into the preadmitted interpreter frame.
    /// A frozen bank stays installed on refusal, so no recovery may run with
    /// an older canonical frame as if it owned the native continuation.
    #[doc(hidden)]
    pub fn publish_integer_bank_before_instruction(
        &mut self,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        frame: NativeIntegerFrame,
        site: &IntegerRecursionBeforeInstructionSite,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let mut bank = self
            .process
            .native_local_call
            .bank
            .take()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let was_frozen = bank.frozen;
        let result = (|| {
            if frame.parent_count > bank.parents.len()
                || frame
                    .x
                    .iter()
                    .zip(bank.x)
                    .any(|(slot, word)| native_integer_word(*slot).ok() != Some(word))
                || frame
                    .y
                    .iter()
                    .zip(bank.y)
                    .any(|(slot, word)| native_integer_word(*slot).ok() != Some(word))
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let capacity = u32::try_from(bank.parents.len())
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let active = u32::try_from(frame.parent_count)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let verified = packet
                .verify_parent_records(&bank.parents, active, capacity)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let parent_count = frame.parent_count;
            self.publish_before_instruction(
                frame,
                &bank.parents[..parent_count],
                verified.actions(),
                site.debit(),
                site,
            )
        })();
        if result.is_ok() {
            bank.frozen = false;
            bank.live_x = 0;
            bank.live_y = 0;
        }
        self.process.native_local_call.bank = Some(bank);
        if was_frozen && result.is_err() {
            panic!("frozen native bank refused preadmitted materialization");
        }
        result
    }

    /// Validate the complete original packet publication before changing slots.
    ///
    /// # Errors
    /// Rejects stale custody, mismatched source, debit, frame, parent or root
    /// metadata, invalid scalar slots or insufficient preadmitted storage.
    ///
    /// # Panics
    /// Panics if an already validated scalar or retained entry becomes invalid
    /// during the allocation-free publication in this exclusive loan.
    pub fn publish_before_instruction<'actions>(
        &mut self,
        frame: NativeIntegerFrame,
        parents: &[dreamvm_native_statepoint::NativeIntegerParentWord],
        actions: impl Iterator<Item = &'actions ExecutionAction>,
        debit: IntegerRecursionInstructionDebit,
        site: &IntegerRecursionBeforeInstructionSite,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.publish_before_instruction_impl(frame, parents, actions, debit, site, true)
    }

    fn publish_before_instruction_impl<'actions>(
        &mut self,
        frame: NativeIntegerFrame,
        parents: &[dreamvm_native_statepoint::NativeIntegerParentWord],
        actions: impl Iterator<Item = &'actions ExecutionAction>,
        debit: IntegerRecursionInstructionDebit,
        site: &IntegerRecursionBeforeInstructionSite,
        publish_x: bool,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let (state_capacity, state_observed, base_y, base_words, base_calls) = (
            state.capacity,
            state.observed,
            state.base_y,
            state.base_words,
            state.base_calls,
        );
        let module = self.request.owner.module();
        if frame.source != site.source()
            || debit != site.debit()
            || frame.source.function.module != module.semantic_identity()
            || frame.source.offset.index() >= module.instructions.len()
            || frame.frame_words != site.frame_words()
            || usize::from(frame.frame_words) > INTEGER_CURRENT_Y_WORDS
            || frame.parent_count != parents.len()
            || parents.len() > state_capacity
            || frame.resume != frame.source.offset.index() as u64 + 1
            || frame.reductions > self.process.fcalls
            || frame.observed_epoch != state_observed
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let function = self
            .request
            .owner
            .function_at_ip(frame.source.offset.index())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if function.entry != frame.source.function.entry
            || debit.source() != frame.source
            || debit.paid_reductions().is_some_and(|paid| {
                paid != LatencyPolicy::cost(&module.instructions[frame.source.offset.index()])
            })
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        // Only sealed live roles may carry heap words at a materialization.
        // Physical dead cells can retain addresses from an earlier collection;
        // qualifying those addresses would inspect storage that owns no root.
        let mut x = [self.process.nil_word; INTEGER_RUNNING_X_WORDS];
        let mut y = [self.heap.non_value(); INTEGER_CURRENT_Y_WORDS];
        for root in site.roots() {
            match root.location {
                StatepointLocation::RunningXBank { index }
                    if usize::from(index) < INTEGER_RUNNING_X_WORDS =>
                {
                    let slot = frame.x[index as usize];
                    if slot == NativeIntegerSlot::NonValue {
                        return Err(NativeLocalCallEntryRefusal::Publication);
                    }
                    x[index as usize] = self.word(slot)?;
                }
                StatepointLocation::ActivationWordSpill { word, .. }
                    if (word as usize) < INTEGER_CURRENT_Y_WORDS =>
                {
                    let slot = frame.y[word as usize];
                    if slot == NativeIntegerSlot::NonValue {
                        return Err(NativeLocalCallEntryRefusal::Publication);
                    }
                    y[word as usize] = self.word(slot)?;
                }
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            }
        }
        let mut count = 0;
        let mut actions = actions;
        for parent in parents {
            let y0 = native_integer_slot(parent.y0)?;
            let action = actions
                .next()
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let target = action
                .target
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if parent.return_coordinate != target.offset().index() as u64 + 1
                || target.source().function.module != module.semantic_identity()
                || action.source.source().function.module != module.semantic_identity()
                || !matches!(
                    action.kind,
                    dreamvm_ir::ControlFlowEdgeKind::CallReturn { .. }
                )
                || action.source.offset().index().checked_add(1) != Some(target.offset().index())
                || !matches!(
                    module.instructions.get(action.source.offset().index()),
                    Some(Instruction::Call { .. })
                )
                || target.offset().index() >= module.instructions.len()
                || y0 == NativeIntegerSlot::NonValue
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            self.word(y0)?;
            count += 1;
        }
        if count != parents.len() || actions.next().is_some() {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let top = base_y + parents.len() + usize::from(frame.frame_words);
        if self.process.y_stack.capacity() < top
            || self.process.call_stack.capacity() < base_calls + parents.len()
            || self.process.x_regs.capacity() < INTEGER_RUNNING_X_WORDS
        {
            return Err(NativeLocalCallEntryRefusal::Allocation);
        }
        // All fallible checks and growth admission precede this publication.
        if publish_x {
            self.process.x_regs.resize(
                self.process.x_regs.len().max(INTEGER_RUNNING_X_WORDS),
                self.process.nil_word,
            );
            self.process.x_regs[..INTEGER_RUNNING_X_WORDS].copy_from_slice(&x);
            for word in self.process.x_regs.iter_mut().skip(INTEGER_RUNNING_X_WORDS) {
                *word = self.process.nil_word;
            }
        }
        self.process
            .y_stack
            .resize(self.process.y_stack.len().max(top), self.process.nil_word);
        self.process.truncate_return_frames(base_calls);
        for (index, parent) in parents.iter().enumerate() {
            self.process.y_stack[base_y + index] = self
                .word(native_integer_slot(parent.y0).expect("parent validated before publication"))
                .expect("scalar validated before publication");
            self.process.push_return_frame(ReturnFrame {
                return_ip: (parent.return_coordinate - 1) as usize,
                return_module: None,
                caller_y_top: base_y + index + 1,
                caller_stack_words: base_words + (index + 1) * 2,
                return_trace: None,
                resident_ets_fold: None,
                retained_y_ceiling: 0,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        for (index, word) in y
            .into_iter()
            .enumerate()
            .take(usize::from(frame.frame_words))
        {
            self.process.y_stack[top - 1 - index] = word;
        }
        if publish_x {
            for word in self.process.y_stack.iter_mut().skip(top) {
                *word = self.process.nil_word;
            }
        }
        self.process.y_top = top;
        self.process.stack_words = base_words
            + parents.len() * 2
            + usize::from(frame.frame_words)
            + usize::from(site.frame_open());
        self.process.ip = frame.source.offset.index();
        self.process.fcalls = frame.reductions;
        let state = self
            .process
            .native_local_call
            .active
            .as_mut()
            .expect("original native owner retained");
        state.parents = parents.len();
        state.frame_words = frame.frame_words;
        state.source = frame.source;
        state.resume = frame.resume;
        state.paid = debit.paid_reductions();
        state.returned_x_clobber = false;
        // The original source and complete current bank now agree. Preserve
        // the same authored call/result prefix as an interpreted stop, without
        // treating the native transport bank or root inventory as an extent.
        if publish_x {
            *self.process.gates.debugger_x_context_mut() = SavedDebuggerXContext::at_source(
                &self.request.owner.0,
                frame.source.offset.index(),
                &module.instructions[frame.source.offset.index()],
            );
        }
        self.published = true;
        Ok(())
    }
    /// Publish a completed native return into the ordinary return consumer.
    ///
    /// # Errors
    /// Rejects NonValue, an increased reduction budget, an invalid word,
    /// stale entry or missing preadmitted result storage.
    pub fn publish_return(
        &mut self,
        result: NativeIntegerSlot,
        reductions: i32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if result == NativeIntegerSlot::NonValue || reductions > self.process.fcalls {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let word = self.word(result)?;
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let (base_y, base_words, base_calls) = (state.base_y, state.base_words, state.base_calls);
        if self.process.x_regs.capacity() < 1 {
            return Err(NativeLocalCallEntryRefusal::Allocation);
        }
        self.process
            .x_regs
            .resize(self.process.x_regs.len().max(1), self.process.nil_word);
        self.process.x_regs[0] = word;
        for word in self.process.x_regs.iter_mut().skip(1) {
            *word = self.process.nil_word;
        }
        for word in self.process.y_stack.iter_mut().skip(base_y) {
            *word = self.process.nil_word;
        }
        self.process.y_top = base_y;
        self.process.stack_words = base_words;
        self.process.truncate_return_frames(base_calls);
        self.process.fcalls = reductions;
        self.process.direct_tail_return_pending = true;
        self.process.native_local_call.active = None;
        self.process.native_local_call.bank = None;
        self.published = true;
        Ok(())
    }
}

/// Lexical reader for synchronous projections inside one native invocation.
/// It owns no heap, roots or resumable state. Its BIF-owned counter capability
/// retires within this reader, before the immutable heap loan ends.
#[doc(hidden)]
pub struct NativeLocalCallReader<'reader, 'owner, 'effect> {
    bif_table: &'reader Option<Arc<dreamvm_bif_erlang::BifTable>>,
    save_calls_depth: &'reader Option<usize>,
    code_load_epoch: &'reader Option<Arc<CodeLoadEpoch>>,
    gates: &'reader DispatchGates,
    selected_call_trace: &'reader Option<SelectedCallTraceEvaluationOwner>,
    resident_lexical_semantic: &'reader ResidentLexicalSemanticHolder,
    terms: &'reader dreamvm_term::RegionSetTermReadLoan<'owner>,
    request: &'reader NativeLocalCallEntryRequest,
    binary: std::cell::RefCell<Option<dreamvm_term::RegionSetScalarBinaryMatch<'reader>>>,
    forwarding_shape: std::cell::Cell<Option<([ProcessWord; 2], usize)>>,
    fixed_counter_result: std::cell::Cell<Option<(ProcessWord, &'static erly_symbols::Atom)>>,
    fixed_counter_atom: std::cell::RefCell<Option<erly_symbols::Atom>>,
    counter: std::cell::RefCell<(
        Option<[ProcessWord; 3]>,
        NativePreparedCountersAddScope<'effect>,
    )>,
}

/// Prepared rootless register writes and exact successor of a scalar match.
#[doc(hidden)]
pub struct NativeBinaryStep {
    /// Original instruction or failure-label coordinate to execute next.
    pub successor: usize,
    /// Canonical words prepared before committing the original match cursor.
    pub writes: [(Register, ProcessWord); INTEGER_RUNNING_X_WORDS],
    /// Prepared prefix of the fixed write bank.
    pub write_count: usize,
}
impl<'reader, 'owner, 'effect> NativeLocalCallReader<'reader, 'owner, 'effect> {
    fn binary_context(
        &self,
        word: ProcessWord,
    ) -> Result<
        std::cell::RefMut<'_, Option<dreamvm_term::RegionSetScalarBinaryMatch<'reader>>>,
        NativeLocalCallEntryRefusal,
    > {
        let mut cached = self.binary.borrow_mut();
        if cached
            .as_ref()
            .is_none_or(|context| !context.matches_word(word))
        {
            let terms: &'reader dreamvm_term::RegionSetTermReadLoan<'owner> = self.terms;
            *cached = terms
                .borrow_scalar_binary_context(word)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
        }
        Ok(cached)
    }

    /// Evaluate the original scalar bit-syntax operation without a build holder.
    /// Creating a context, non-scalar outputs and unsupported commands decline
    /// before any cursor or register update.
    ///
    /// # Errors
    /// Rejects a foreign source or a word outside the original reader's owner.
    #[doc(hidden)]
    pub fn try_binary_operation(
        &self,
        source: InstructionSource,
        bank: &[NativeIntegerSlot; INTEGER_RUNNING_X_WORDS],
    ) -> Result<Option<NativeBinaryStep>, NativeLocalCallEntryRefusal> {
        let owner = &self.request.owner;
        let module = owner.module();
        if source.function.module != module.semantic_identity() {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let ip = source.offset.index();
        let slot = |register: Register| match register {
            Register::X(index) => bank.get(usize::from(index)).copied(),
            Register::Y(_) => None,
        };
        let Some(instruction) = module.instructions.get(ip) else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        match instruction {
            Instruction::BsStartMatch3 {
                src: Operand::Register(src),
                dst,
                ..
            }
            | Instruction::BsStartMatch4 {
                src: Operand::Register(src),
                dst,
                ..
            } => {
                if !matches!(dst, Register::X(index) if usize::from(*index) < INTEGER_RUNNING_X_WORDS)
                {
                    return Ok(None);
                }
                let Some(input) = slot(*src) else {
                    return Ok(None);
                };
                let word = match input {
                    // The following canonical reader qualifies this exact word.
                    // Avoid an independent projection whose view is discarded.
                    NativeIntegerSlot::Resident(word) => word,
                    _ => self.word(input)?,
                };
                if self.binary_context(word)?.is_none() {
                    return Ok(None);
                }
                Ok(Some(NativeBinaryStep {
                    successor: ip + 1,
                    writes: [(*dst, word); INTEGER_RUNNING_X_WORDS],
                    write_count: 1,
                }))
            }
            Instruction::BsMatch {
                fail,
                ctx: Operand::Register(ctx),
                commands,
            } => {
                let Some(input) = slot(*ctx) else {
                    return Ok(None);
                };
                let word = match input {
                    // The following canonical reader qualifies this exact word.
                    // Avoid an independent projection whose view is discarded.
                    NativeIntegerSlot::Resident(word) => word,
                    _ => self.word(input)?,
                };
                let mut destinations = smallvec::smallvec![*ctx];
                for command in commands {
                    match command {
                        BsMatchCommand::Integer {
                            dst: Register::X(index),
                            flags,
                            size,
                            unit,
                            ..
                        } if usize::from(*index) < INTEGER_RUNNING_X_WORDS
                            && !flags.signed
                            && !flags.little
                            && !flags.native
                            && size
                                .checked_mul(u64::from(*unit))
                                .is_some_and(|bits| bits <= 60) =>
                        {
                            if destinations.len() == INTEGER_RUNNING_X_WORDS {
                                return Ok(None);
                            }
                            destinations.push(Register::X(*index));
                        }
                        BsMatchCommand::NeverMatches
                        | BsMatchCommand::EnsureAtLeast { .. }
                        | BsMatchCommand::EnsureExactly { .. }
                        | BsMatchCommand::Eq { .. }
                        | BsMatchCommand::Skip { .. } => {}
                        _ => return Ok(None),
                    }
                }
                let argument_count = 1 + destinations.len();
                let arguments = [word; INTEGER_RUNNING_X_WORDS + 1];
                let answer = ResidentBinaryMatchAnswer {
                    operation: ResidentBinaryMatchOperation::Match {
                        instruction_ip: ip,
                        opcode_debit: Some(0),
                    },
                    input_count: 1,
                    destinations,
                    cursor_update: None,
                };
                let mismatch = module.label_offsets.get(fail).copied();
                let mut cached = self.binary_context(word)?;
                let Some(context) = cached.as_mut() else {
                    return Ok(None);
                };
                context.with_source(|source| {
                    let evaluated = answer.evaluate_from_source_ref(
                        &arguments[..argument_count], owner, ip, None, source,
                    ).map_err(|_| dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let Some((values, include_context)) = evaluated else {
                        return Ok((mismatch.map(|successor| NativeBinaryStep {
                            successor, writes: [(*ctx, word); INTEGER_RUNNING_X_WORDS], write_count: 0,
                        }), false));
                    };
                    if !include_context { return Ok((None, false)); }
                    let mut writes = [(*ctx, word); INTEGER_RUNNING_X_WORDS];
                    let mut write_count = 1;
                    for (value, destination) in values.iter().zip(answer.destinations.iter().skip(1)) {
                        let dreamvm_term::PreparedResidentBinaryMatchValue::Small(value) = value else {
                            return Ok((None, false));
                        };
                        let result = dreamvm_term::execution_word_proof().small(*value)
                            .map_err(|_| dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        writes[write_count] = (*destination, result);
                        write_count += 1;
                    }
                    Ok((Some(NativeBinaryStep { successor: ip + 1, writes, write_count }), true))
                }).map_err(|_| NativeLocalCallEntryRefusal::Publication)
            }
            _ => Ok(None),
        }
    }

    /// Select the original external-call entry debit without applying its body.
    ///
    /// # Errors
    /// Refuses a foreign source or a source that is not this bound CallExt.
    #[doc(hidden)]
    pub fn external_call_entry_cost(
        &self,
        source: InstructionSource,
    ) -> Result<i32, NativeLocalCallEntryRefusal> {
        let owner = &self.request.owner;
        let module = owner.module();
        let offset = source.offset.index();
        let Some(
            instruction @ (Instruction::CallExt { dest, .. }
            | Instruction::CallExtOnly { dest, .. }),
        ) = module.instructions.get(offset)
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let table = self
            .bif_table
            .as_deref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        // Which function owns the site and which original dispatch policy its
        // target has are fixed for this generation and this VM's BIF tables, so
        // they are worked out the first time the site is seen. The source is
        // still checked against the recorded function on every call.
        let activated = owner.activated_module();
        let (entry, target) = match activated.site_fact(offset) {
            Some(word) => unpack_entry_cost_fact(word),
            None => {
                let function = owner
                    .function_at_ip(offset)
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let target = dest
                    .bif_ref()
                    .and_then(|bif| table.saved_call_dispatch(bif))
                    .or_else(|| {
                        original_mfa_entry_dispatch(
                            table,
                            owner.atom(dest.module).atom(),
                            owner.atom(dest.function).atom(),
                            dest.arity,
                        )
                    });
                let entry = function.entry.0;
                activated.record_site_fact(offset, pack_entry_cost_fact(entry, target));
                (entry, target)
            }
        };
        if source.function.module != module.semantic_identity() || source.function.entry.0 != entry
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        Ok(select_original_entry_debit(
            LatencyPolicy::cost(instruction),
            true,
            self.save_calls_depth.is_some(),
            target,
        )
        .min(i32::MAX as u32) as i32)
    }

    /// Borrow the original VM epoch while this reader is live.
    ///
    /// # Panics
    ///
    /// Panics if the dispatcher has not installed this process's code epoch.
    pub fn code_epoch(&self) -> &AtomicU64 {
        self.code_load_epoch
            .as_ref()
            .expect("dispatcher installs a code-load epoch before execution")
            .as_atomic()
    }
    fn word(&self, slot: NativeIntegerSlot) -> Result<ProcessWord, NativeLocalCallEntryRefusal> {
        let proof = dreamvm_term::execution_word_proof();
        match slot {
            NativeIntegerSlot::Small(value) => proof
                .small(value)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot),
            NativeIntegerSlot::Resident(word) => self
                .terms
                .with_term_ref(word, |_| word)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot),
            NativeIntegerSlot::Nil => Ok(proof.nil()),
            NativeIntegerSlot::NonValue => Ok(proof.non_value()),
        }
    }
    /// Probe a canonical pure argument return under this original heap loan.
    /// # Errors
    /// Rejects a word that cannot be qualified against this process heap.
    #[doc(hidden)]
    pub fn probe_argument_forwarding(
        &self,
        bif: BifRef,
        arguments: [NativeIntegerSlot; 2],
    ) -> Result<Option<(usize, i32)>, NativeLocalCallEntryRefusal> {
        let mut words = [dreamvm_term::execution_word_proof().nil(); 2];
        for (word, argument) in words.iter_mut().zip(arguments) {
            *word = match argument {
                // The canonical BIF reader qualifies every projected argument
                // under the loan below; avoid a separate discarded projection.
                NativeIntegerSlot::Resident(resident) => resident,
                _ => self.word(argument)?,
            };
        }
        let Some(table) = self.bif_table.as_deref() else {
            return Ok(None);
        };
        {
            let backend = DirectProcessBifTermBackend {
                arguments: &words,
                context: self.terms,
            };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
            // This heap loan excludes movement and graph-edge mutation. Reuse
            // only the successful bounded shape for the same original words;
            // the current provider and cost still qualify every invocation.
            let cached = self
                .forwarding_shape
                .get()
                .filter(|(retained, _)| *retained == words);
            let projected = if let Some((_, ordinal)) = cached
                && table.is_selected_argument_forwarding(bif)
            {
                table
                    .reduction_cost(bif, args)
                    .ok()
                    .map(|cost| (ordinal, cost))
            } else {
                let projected = table.probe_argument_forwarding(bif, args);
                self.forwarding_shape
                    .set(projected.map(|(ordinal, _)| (words, ordinal)));
                projected
            };
            Ok(projected.map(|(ordinal, cost)| {
                let cost = table
                    .external_call_body_cost(bif, cost)
                    .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
                    .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                    .unwrap_or(0)
                    .min(i32::MAX as u32) as i32;
                (ordinal, cost)
            }))
        }
    }

    /// Invoke the canonical fixed counter body inside this original heap loan.
    /// The fixed return word is admitted before any effect; argument rejection
    /// keeps ordinary exception publication without applying an update.
    #[doc(hidden)]
    pub fn try_fixed_counter_add(
        &self,
        bif: BifRef,
        arguments: [NativeIntegerSlot; 3],
        result: ProcessWord,
        reductions: i32,
    ) -> Result<Option<i32>, NativeLocalCallEntryRefusal> {
        if !matches!(arguments[1], NativeIntegerSlot::Small(_))
            || !matches!(arguments[2], NativeIntegerSlot::Small(_))
            || self.gates.resident_stateless_bif().is_some()
            || self.selected_call_trace.is_some()
            || self.gates.selected_completed_call_trace_entry().is_some()
            || self.resident_lexical_semantic.identity.is_some()
        {
            return Ok(None);
        }
        let retained_result = self
            .fixed_counter_result
            .get()
            .filter(|(word, _)| *word == result);
        if retained_result.is_none() {
            self.word(NativeIntegerSlot::Resident(result))?;
        }
        let mut words = [dreamvm_term::execution_word_proof().nil(); 3];
        for (word, argument) in words.iter_mut().zip(arguments) {
            *word = match argument {
                NativeIntegerSlot::Resident(word) => word,
                _ => self.word(argument)?,
            };
        }
        let Some(table) = self.bif_table.as_deref() else {
            return Ok(None);
        };
        if !table.is_selected_counters_add(bif) {
            return Ok(None);
        }
        let Some(cost) = table.entry_view(bif).and_then(|entry| {
            (entry.visibility == dreamvm_bif_traits::BifVisibility::Public)
                .then(|| entry.cost_model.constant())
                .flatten()
        }) else {
            return Ok(None);
        };
        let cost = table
            .external_call_body_cost(bif, cost)
            .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
            .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
            .unwrap_or(0)
            .min(i32::MAX as u32) as i32;
        if reductions <= cost {
            return Ok(None);
        }
        let atom = if let Some((_, atom)) = retained_result {
            atom
        } else {
            let proof = dreamvm_term::execution_word_proof();
            let dreamvm_term::DecodedExecutionWord::Atom(index) = proof
                .classify_raw(proof.execution_bits(result))
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?
            else {
                return Err(NativeLocalCallEntryRefusal::Slot);
            };
            let atom = dreamvm_term::atom_registry::resolve(index)
                .filter(|entry| entry.name() == "ok")
                .ok_or(NativeLocalCallEntryRefusal::Slot)?
                .atom_index()
                .atom();
            self.fixed_counter_result.set(Some((result, atom)));
            atom
        };
        let mut counter = self.counter.borrow_mut();
        let (retained_words, prepared_scope) = &mut *counter;
        if *retained_words != Some(words) || prepared_scope.expected_bif != Some(bif) {
            prepared_scope.retire();
            prepared_scope.expected_bif = Some(bif);
            *retained_words = Some(words);
        }
        prepared_scope.begin_call();
        let mut remaining = reductions;
        let mut incident = None;
        let mut retirement = Vec::new();
        let mut atom_owner = self.fixed_counter_atom.borrow_mut();
        let prepared_atom = atom_owner.take().unwrap_or_else(|| atom.clone());
        let invocation = {
            let backend = DirectProcessBifTermBackend {
                arguments: &words,
                context: self.terms,
            };
            ProcessImpl::invoke_resident_stateless_body(
                ResidentBifTarget::Stateless(bif),
                ResidentStatelessBifSite::CallExt,
                &mut incident,
                &mut retirement,
                &mut remaining,
                &backend,
                table,
                Some(prepared_atom),
                Some(prepared_scope),
            )
        }
        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        if let Some(incident) = incident {
            std::panic::resume_unwind(incident);
        }
        if !retirement.is_empty() {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        match invocation {
            ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(returned),
                retained_pins,
            } if &returned == atom && retained_pins.is_empty() => {
                *atom_owner = Some(returned);
                Ok(Some(remaining))
            }
            ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::Exception { value: None, .. },
                retained_pins,
            } if retained_pins.is_empty() => Ok(None),
            _ => Err(NativeLocalCallEntryRefusal::Publication),
        }
    }
}

impl Drop for NativeLocalCallLoan<'_, '_> {
    fn drop(&mut self) {
        if !self.published
            && self
                .process
                .native_local_call
                .active
                .as_ref()
                .is_some_and(|state| state.resume == 0)
        {
            self.process.native_local_call.active = None;
        }
    }
}

impl<'a, 'ctx> Dispatcher<'a, 'ctx> {
    /// Inspect the original process-owned bank after a native entry refusal.
    /// A refused loan cannot hand ordinary bytecode a frozen frame.
    #[doc(hidden)]
    pub fn frozen_native_integer_bank_pending(&self) -> bool {
        self.process.frozen_native_integer_bank_pending()
    }

    /// Preadmit one caller attachment against this dispatcher's retained owner.
    ///
    /// The cold scoped entry has no parked ProcessImpl dispatch owner. Validate
    /// against the actual current module before allocating its spare storage.
    #[doc(hidden)]
    pub fn prepare_external_caller_storage(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        retirement: Box<dyn NativeExternalCallerRetirement>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.process
            .validate_native_local_call_entry_for_owner(request, self.cur_module.owner())?;
        self.process
            .prepare_validated_external_caller_storage(retirement)
    }

    /// Run one original native continuation under this dispatcher's retained
    /// module owner, then restore that owner before publishing any outcome.
    ///
    /// The callback cannot retain the dispatcher borrow. Its result, error,
    /// or unwind therefore crosses the same owner-save boundary before the
    /// scheduler settles the native continuation.
    #[doc(hidden)]
    pub fn with_native_resume<R>(&mut self, resume: impl FnOnce(&mut Self) -> R) -> R {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resume(self)));
        self.save_dispatch_module();
        match result {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Run a cold native entry against this dispatcher's original context.
    ///
    /// A declined entry leaves the dispatcher and module owner installed so
    /// ordinary bytecode can continue in this same slot. A produced result or
    /// unwind saves the current owner before it leaves the dispatcher.
    #[doc(hidden)]
    pub fn with_native_term_entry<R>(
        &mut self,
        enter: impl FnOnce(&mut Self) -> Option<R>,
    ) -> Option<R> {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| enter(self)));
        match result {
            Ok(Some(result)) => {
                self.save_dispatch_module();
                Some(result)
            }
            Ok(None) => None,
            Err(payload) => {
                self.save_dispatch_module();
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Prepare one cold term entry with the Task's existing lexical workspace.
    ///
    /// The workspace is attached only for the entry attempt and is cleared
    /// before the dispatch owner is saved or the result leaves this method.
    #[doc(hidden)]
    pub fn with_native_term_entry_lexical<R>(
        &mut self,
        workspace: &'ctx mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &'ctx mut bool,
        zero_charge_lexical_root_admissions: &'ctx mut usize,
        enter: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let context = self
            .proc_ctx
            .as_deref_mut()
            .expect("scheduler native term entry retains its original ProcessBifCtx");
        assert!(
            context.lexical_semantics.is_none(),
            "cold term entry attaches the Task workspace only once"
        );
        context.lexical_semantics = Some(ProcessBifLexicalSemantics {
            workspace,
            read_used_this_lease,
            zero_charge_lexical_root_admissions,
        });

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| enter(self)));
        self.proc_ctx
            .as_deref_mut()
            .expect("cold term entry retains its original ProcessBifCtx")
            .lexical_semantics = None;

        match result {
            Ok(result) => {
                self.save_dispatch_module();
                result
            }
            Err(payload) => {
                self.save_dispatch_module();
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Borrow the original code server and BIF table for one selected entry.
    #[doc(hidden)]
    pub fn with_native_binding<R>(
        &mut self,
        callback: impl FnOnce(&mut dreamvm_code_server::CodeServer, &dreamvm_bif_erlang::BifTable) -> R,
    ) -> Option<R> {
        let context = self.proc_ctx.as_deref_mut()?;
        let code_server = context.code_server.as_ref()?;
        let mut server = code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(callback(&mut server, self.bif_table))
    }

    fn dispatch_native_call_ext(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        published: bool,
        source: InstructionSource,
        success_ip: usize,
        opcode_debit: u32,
        mut prepared_scope: Option<&mut NativePreparedCountersAddScope<'_>>,
    ) -> Result<NativeCallExtDispatchOutcome, NativeLocalCallEntryRefusal> {
        self.process
            .validate_native_local_call_entry_for_owner(request, self.cur_module.owner())?;
        if published {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.process.ip != source.offset.index()
            || state.source != source
            || state.paid != Some(opcode_debit)
            || state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }

        let module = &request.owner;
        let Some(instruction @ Instruction::CallExt { arity, dest }) =
            module.module().instructions.get(source.offset.index())
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if LatencyPolicy::cost(instruction) != opcode_debit {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let success_ip = checked_call_ext_successor(source.offset.index(), success_ip)?;
        #[cfg(feature = "scoped-term-control-jit")]
        if request.entry_mode == NativeLocalCallEntryMode::TermControl {
            if self.process.native_local_call.pending_external.is_some() {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            #[cfg(feature = "test-observability")]
            if SCOPED_CALLER_ADMISSION_REFUSAL.get() == Some((source, false)) {
                SCOPED_CALLER_ADMISSION_REFUSAL.set(Some((source, true)));
                return Err(NativeLocalCallEntryRefusal::Allocation);
            }
            // A scalar invocation's spare can retain its executable-return
            // hook. Scoped coordinates own no executable across this call, so
            // preadmit their rootless frame without consuming that other hook.
            let mut attachment = NativeExternalCallerAttachmentBox::try_new(None)?;
            attachment.successor = Some(InstructionSource {
                function: source.function,
                offset: InstructionOffset::new(success_ip),
            });
            attachment.state = self.process.native_local_call.active.take();
            self.process.gates.note_native_state();
            self.process.native_local_call.pending_external = Some(attachment);
        }
        let call_ext = self.op_call_ext_with_prepared_scope(
            arity,
            dest,
            module,
            prepared_scope.as_deref_mut(),
        );
        let step = match call_ext {
            Ok(step) => step,
            Err(InterpError::StatelessBifDispatchRequested { mut request })
                if request.inline_admission.is_some() =>
            {
                let selected_prepared_scope = match prepared_scope.take() {
                    Some(scope)
                        if matches!(request.target(), ResidentBifTarget::Stateless(bif)
                            if Some(bif) == scope.expected_bif()
                                && self.bif_table.is_selected_counters_add(bif)) =>
                    {
                        Some(scope)
                    }
                    Some(scope) => {
                        scope.retire();
                        None
                    }
                    None => None,
                };
                match self.try_inline_stateless_bif_request(
                    &mut request,
                    true,
                    selected_prepared_scope,
                ) {
                    Ok(InlineStatelessBifSettlement::Direct) => {
                        self.process.ip = success_ip;
                        DispatchStep::Continue
                    }
                    Ok(InlineStatelessBifSettlement::Replay) => {
                        match self.finish_resident_stateless_bif_replay_with_lender(Some(module)) {
                            Ok(step) => step,
                            Err(error) => {
                                return Ok(NativeCallExtDispatchOutcome::Pending(error));
                            }
                        }
                    }
                    Ok(InlineStatelessBifSettlement::Pending(invocation)) => {
                        return Ok(NativeCallExtDispatchOutcome::Pending(
                            InterpError::StatelessBifSettlementReady {
                                request,
                                invocation,
                            },
                        ));
                    }
                    Ok(InlineStatelessBifSettlement::Declined) => {
                        self.process
                            .publish_resident_stateless_bif_inline_admission(&mut request)
                            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                        return Ok(NativeCallExtDispatchOutcome::Pending(
                            InterpError::StatelessBifDispatchRequested { request },
                        ));
                    }
                    Err(error) => {
                        if let Err(failure) = self
                            .process
                            .publish_resident_stateless_bif_inline_admission(&mut request)
                        {
                            return Ok(NativeCallExtDispatchOutcome::Pending(
                                InterpError::StatelessBifDispatchFailed(failure),
                            ));
                        }
                        return Ok(NativeCallExtDispatchOutcome::Pending(error));
                    }
                }
            }
            Err(InterpError::NativeLocalCallEntryRequested(target_request)) => {
                if self.native_call_ext_target_entry_handoff_is_valid(
                    request,
                    source,
                    success_ip,
                    &target_request,
                ) {
                    return Ok(NativeCallExtDispatchOutcome::Handoff {
                        pending: Some(InterpError::NativeLocalCallEntryRequested(target_request)),
                    });
                }
                return Ok(NativeCallExtDispatchOutcome::Pending(
                    InterpError::NativeLocalCallEntryRequested(target_request),
                ));
            }
            Err(error) => return Ok(NativeCallExtDispatchOutcome::Pending(error)),
        };
        if matches!(step, DispatchStep::Continue) {
            let mut postlude_ip = self.process.ip;
            let mut postlude_fcalls = self.process.fcalls;
            let signal_drained = match self
                .finish_successful_instruction_postlude(&mut postlude_ip, &mut postlude_fcalls)
            {
                Ok(signal_drained) => signal_drained,
                Err(error) => return Ok(NativeCallExtDispatchOutcome::Pending(error)),
            };
            let next_ip = self.process.ip;
            let same_owner = request.owner.same_owner(self.cur_module.owner());
            #[cfg(feature = "scoped-term-control-jit")]
            if !signal_drained
                && same_owner
                && next_ip == success_ip
                && self.process.native_local_call.active.is_none()
                && self
                    .process
                    .native_local_call
                    .pending_external
                    .as_ref()
                    .is_some_and(|attachment| {
                        attachment.retirement.is_none()
                            && attachment
                                .successor
                                .is_some_and(|successor| successor.offset.index() == success_ip)
                            && attachment.state.as_ref().is_some_and(|state| {
                                state.entry_mode == NativeLocalCallEntryMode::TermControl
                                    && state.generation == request.generation
                                    && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                                    && state.source == source
                                    && state.paid == Some(opcode_debit)
                            })
                    })
            {
                // A synchronous BIF never commits this rootless caller to a
                // callee frame. Move its original paid holder back before the
                // existing same-source completion check; external returns keep
                // their ordinary frame attachment and return authority.
                let mut attachment = self
                    .process
                    .native_local_call
                    .pending_external
                    .take()
                    .expect("qualified original rootless caller");
                self.process.native_local_call.active = attachment.state.take();
            }
            let original_holder_remains = self
                .process
                .native_local_call
                .active
                .as_ref()
                .is_some_and(|state| {
                    state.generation == request.generation
                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        && state.source == source
                        && state.paid == Some(opcode_debit)
                });
            if same_owner && next_ip == success_ip && original_holder_remains {
                if signal_drained {
                    return Ok(NativeCallExtDispatchOutcome::Handoff { pending: None });
                }
                self.process
                    .native_local_call
                    .active
                    .as_mut()
                    .expect("validated original native holder")
                    .paid = None;
                return Ok(NativeCallExtDispatchOutcome::Completed { next_ip });
            }
            if next_ip != source.offset.index() || !same_owner || !original_holder_remains {
                return Ok(NativeCallExtDispatchOutcome::Handoff { pending: None });
            }
            unreachable!("a completed CallExt must advance or transfer its execution owner");
        }

        // `DispatchStep::Halt` is emitted by `op_return`, not by the CallExt
        // funnel. External halt calls use `HaltCaller` and remain an error
        // outcome, so the ordinary terminal mapping is exhaustive here.
        let terminal = self.finalize_step(step);
        match terminal {
            Err(error) => Ok(NativeCallExtDispatchOutcome::Pending(error)),
            Ok(_) => unreachable!("CallExt cannot return the process from op_return"),
        }
    }

    fn native_call_ext_target_entry_handoff_is_valid(
        &self,
        caller_request: &NativeLocalCallEntryRequest,
        source: InstructionSource,
        success_ip: usize,
        target_request: &NativeLocalCallEntryRequest,
    ) -> bool {
        let Some(frame) = self.process.call_stack.last() else {
            return false;
        };
        !target_request.is_return_resume()
            && target_request.kind() == NativeLocalCallKind::Call
            && target_request.entry_ip() == self.process.ip
            && !caller_request.same_invocation(target_request)
            && self
                .process
                .validate_native_local_call_entry_for_owner(target_request, self.cur_module.owner())
                .is_ok()
            && source.offset.index().checked_add(1) == Some(success_ip)
            && frame.return_ip == success_ip
            && frame
                .return_module
                .as_ref()
                .is_some_and(|owner| caller_request.owner.same_owner(owner))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "keep the exact loan, source, debit, operation, and successor proof explicit"
    )]
    fn dispatch_native_term_operation(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        published: bool,
        source: InstructionSource,
        opcode_debit: u32,
        operation: dreamvm_native_statepoint::TermControlOperation,
        success_ip: Option<usize>,
        failure_ip: Option<usize>,
    ) -> Result<NativeTermOperationDispatchOutcome, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::TermControlOperation as Operation;

        self.process
            .validate_native_local_call_entry_for_owner(request, self.cur_module.owner())?;
        if published {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.process.ip != source.offset.index()
            || state.source != source
            || state.paid != Some(opcode_debit)
            || state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }

        let module = &request.owner;
        let instruction = module
            .module()
            .instructions
            .get(source.offset.index())
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if LatencyPolicy::cost(instruction) != opcode_debit {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let matches_operation = native_term_operation_matches_instruction(operation, instruction);
        if !matches_operation {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let mut ip = source.offset.index();
        let mut fcalls = self.process.fcalls;
        let mut force_handoff = false;
        let mut pending_step = None;
        if let Instruction::CallOnly { arity, label } = instruction {
            let entry_ip = success_ip.ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if failure_ip.is_some() || entry_ip != request.entry_ip {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            match self.op_call_only_with_native_entry(arity, label, module, Some(entry_ip)) {
                Ok(NativeTermCallOnlyStep::Declined) => {
                    return Ok(NativeTermOperationDispatchOutcome::Declined);
                }
                Ok(NativeTermCallOnlyStep::SameEntry { target_ip }) => {
                    if target_ip != entry_ip {
                        return Ok(NativeTermOperationDispatchOutcome::Pending(
                            InterpError::MalformedLexicalOperand,
                        ));
                    }
                    ip = target_ip;
                }
                Ok(NativeTermCallOnlyStep::Dispatch(DispatchStep::Continue)) => {
                    // Canonical trace or an ordinary local intercept changed
                    // the tail-call state, so retire this suffix after its
                    // original successful-instruction postlude.
                    force_handoff = true;
                    ip = self.process.ip;
                }
                Ok(NativeTermCallOnlyStep::Dispatch(step)) => {
                    pending_step = Some(step);
                    ip = self.process.ip;
                }
                Err(InterpError::NativeLocalCallEntryRequested(target_request))
                    if target_request.entry_ip == self.process.ip
                        && target_request.kind == NativeLocalCallKind::Only
                        && self
                            .process
                            .validate_native_local_call_entry_for_owner(
                                &target_request,
                                self.cur_module.owner(),
                            )
                            .is_ok() =>
                {
                    return Ok(NativeTermOperationDispatchOutcome::Handoff {
                        pending: Some(InterpError::NativeLocalCallEntryRequested(target_request)),
                    });
                }
                Err(error) => {
                    return Ok(NativeTermOperationDispatchOutcome::Pending(error));
                }
            }
            // CallOnly uses canonical process state for trace, intercept and
            // frame publication. Pull its resulting reduction count back into
            // the local dispatcher state before the shared postlude.
            fcalls = self.process.fcalls;
        } else {
            match self.dispatch_instr(instruction, module, fcalls, &mut ip, &mut fcalls) {
                Ok(()) => {}
                Err(DispatchStop::Step(step)) => pending_step = Some(step),
                Err(DispatchStop::Error(InterpError::StatelessBifDispatchRequested {
                    mut request,
                })) if request.inline_admission.is_some()
                    && matches!(operation, Operation::GcBif2 | Operation::Bif0) =>
                {
                    match self.try_inline_stateless_bif_request(&mut request, true, None) {
                        Ok(InlineStatelessBifSettlement::Direct) => {
                            let Some(next_ip) = success_ip else {
                                return Ok(NativeTermOperationDispatchOutcome::Pending(
                                    InterpError::MalformedLexicalOperand,
                                ));
                            };
                            self.process.ip = next_ip;
                            ip = next_ip;
                            fcalls = self.process.fcalls;
                        }
                        Ok(InlineStatelessBifSettlement::Replay) => {
                            match self
                                .finish_resident_stateless_bif_replay_with_lender(Some(module))
                            {
                                Ok(DispatchStep::Continue) => {
                                    ip = self.process.ip;
                                    fcalls = self.process.fcalls;
                                }
                                Ok(step) => pending_step = Some(step),
                                Err(error) => {
                                    return Ok(NativeTermOperationDispatchOutcome::Pending(error));
                                }
                            }
                        }
                        Ok(InlineStatelessBifSettlement::Pending(invocation)) => {
                            return Ok(NativeTermOperationDispatchOutcome::Pending(
                                InterpError::StatelessBifSettlementReady {
                                    request,
                                    invocation,
                                },
                            ));
                        }
                        Ok(InlineStatelessBifSettlement::Declined) => {
                            self.process
                                .publish_resident_stateless_bif_inline_admission(&mut request)
                                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                            return Ok(NativeTermOperationDispatchOutcome::Pending(
                                InterpError::StatelessBifDispatchRequested { request },
                            ));
                        }
                        Err(error) => {
                            if let Err(failure) = self
                                .process
                                .publish_resident_stateless_bif_inline_admission(&mut request)
                            {
                                return Ok(NativeTermOperationDispatchOutcome::Pending(
                                    InterpError::StatelessBifDispatchFailed(failure),
                                ));
                            }
                            return Ok(NativeTermOperationDispatchOutcome::Pending(error));
                        }
                    }
                }
                Err(DispatchStop::Error(error)) => {
                    self.process.ip = ip;
                    self.process.fcalls = fcalls;
                    return Ok(NativeTermOperationDispatchOutcome::Pending(error));
                }
            }
        }

        if let Some(step) = pending_step {
            self.process.ip = ip;
            self.process.fcalls = fcalls;
            return match self.finalize_step(step) {
                Err(error) => Ok(NativeTermOperationDispatchOutcome::Pending(error)),
                Ok(_) => unreachable!("term-control operations cannot halt the process"),
            };
        }

        self.process.ip = ip;
        self.process.fcalls = fcalls;
        let holder = self
            .process
            .native_local_call
            .active
            .as_mut()
            .filter(|state| {
                state.generation == request.generation
                    && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    && state.source == source
                    && state.paid == Some(opcode_debit)
            });
        if let Some(holder) = holder {
            // This source has completed. The next same-loan operation pays its
            // own debit, including when this operation transfers control back
            // to the sealed loop entry.
            holder.paid = None;
        }

        let signal_drained = match self.finish_successful_instruction_postlude(&mut ip, &mut fcalls)
        {
            Ok(signal_drained) => signal_drained,
            Err(error) => return Ok(NativeTermOperationDispatchOutcome::Pending(error)),
        };
        self.process.ip = ip;
        self.process.fcalls = fcalls;

        if force_handoff || signal_drained {
            return Ok(NativeTermOperationDispatchOutcome::Handoff { pending: None });
        }
        let same_owner = request.owner.same_owner(self.cur_module.owner());
        let original_holder_remains =
            self.process
                .native_local_call
                .active
                .as_ref()
                .is_some_and(|state| {
                    state.generation == request.generation
                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        && state.source == source
                        && state.paid.is_none()
                });
        if !same_owner || !original_holder_remains {
            return Ok(NativeTermOperationDispatchOutcome::Handoff { pending: None });
        }
        let selected_clause =
            if let (Operation::SelectVal, Instruction::SelectVal { fail, cases, .. }) =
                (operation, instruction)
            {
                resolve_label(module.module(), *fail).ok() == Some(ip)
                    || cases
                        .iter()
                        .any(|(_, label)| resolve_label(module.module(), *label).ok() == Some(ip))
            } else {
                false
            };
        if success_ip != Some(ip) && failure_ip != Some(ip) && !selected_clause {
            let function_clause_fail_label = if failure_ip.is_none() {
                match (operation, instruction) {
                    (Operation::IsInteger, Instruction::IsInteger { fail, .. })
                    | (Operation::IsGe, Instruction::IsGe { fail, .. })
                    | (Operation::GcBif2, Instruction::GcBif2 { fail, .. })
                        if *fail != Label::NO_FAIL =>
                    {
                        Some(*fail)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let function_info_ip = ip.checked_add(1).and_then(|mut cursor| {
                while matches!(
                    module.module().instructions.get(cursor),
                    Some(Instruction::Line { .. })
                ) {
                    cursor = cursor.checked_add(1)?;
                }
                Some(cursor)
            });
            let is_original_function_target = function_clause_fail_label.is_some_and(|fail| {
                resolve_label(module.module(), fail).ok() == Some(ip)
                    && matches!(
                        module.module().instructions.get(ip),
                        Some(Instruction::Label { n }) if *n == fail.0
                    )
                    && function_info_ip
                        .and_then(|func_info_ip| module.module().instructions.get(func_info_ip))
                        .is_some_and(|instruction| {
                            let Some(current_function) =
                                module.module().function_at_ip(request.entry_ip)
                            else {
                                return false;
                            };
                            matches!(
                                instruction,
                                Instruction::FuncInfo {
                                    module: func_info_module,
                                    function,
                                    arity,
                                } if current_function.name == *function
                                    && current_function.arity == *arity
                                    && module.module().atom(*func_info_module).is_some_and(
                                        |name| name == module.module().module_name()
                                    )
                            )
                        })
            });
            if is_original_function_target {
                // This operation completed on its exact fail label, followed
                // only by source line markers and this function's FuncInfo.
                // Leave the IP at the label so ordinary dispatch preserves
                // line handling and raises function_clause without retrying.
                return Ok(NativeTermOperationDispatchOutcome::Handoff { pending: None });
            }
            return Ok(NativeTermOperationDispatchOutcome::Pending(
                InterpError::MalformedLexicalOperand,
            ));
        }
        Ok(NativeTermOperationDispatchOutcome::Completed { next_ip: ip })
    }

    /// Lend a term continuation the exact slot BIF context and current
    /// dispatch owner already held by this dispatcher.
    ///
    /// The continuation is validated against `cur_module` because `new`
    /// moves the original owner out of `ProcessImpl::dispatch_module`. This
    /// method creates no replacement owner or process context.
    #[doc(hidden)]
    pub fn with_native_local_call_context<'loan, R>(
        &'loan mut self,
        request: &'loan NativeLocalCallEntryRequest,
        identity_runtime_owner: Option<&'loan dreamvm_term::VmIdentityRuntimeOwner>,
        callback: impl FnOnce(NativeLocalCallContextLoan<'loan, 'a, 'ctx>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let current_owner = self.cur_module.owner();
        let process_bif_ctx = self
            .proc_ctx
            .as_deref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        self.process
            .validate_native_local_call_entry_for_owner(request, current_owner)?;
        ProcessImpl::validate_native_local_call_context(
            request,
            &self.process.pid,
            process_bif_ctx,
            None,
        )?;
        if process_bif_ctx.lexical_semantics.is_none() {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if identity_runtime_owner
            .is_some_and(|owner| !owner.belongs_to_vm(process_bif_ctx.services.identity_domain()))
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(callback(NativeLocalCallContextLoan {
            dispatcher: self,
            request,
            identity_runtime_owner,
            published: false,
        }))
    }

    /// Lend the current resident heap, accepted integer call, and exact
    /// resident callback while this dispatcher's original owners remain live.
    /// A private budget poll may read the live resident after its inner term
    /// reader ends, but cannot reborrow the heap controller or collect.
    #[doc(hidden)]
    pub fn with_native_local_call_entry<R>(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        identity_runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        callback: impl for<'loan, 'heap> FnOnce(
            NativeLocalCallLoan<'loan, 'heap>,
            &'loan mut ProcessBifCtx<'ctx>,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.process
            .validate_native_local_call_entry_for_owner(request, self.cur_module.owner())?;
        let process_bif_ctx = self
            .proc_ctx
            .as_deref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        ProcessImpl::validate_native_local_call_context(
            request,
            &self.process.pid,
            process_bif_ctx,
            None,
        )?;
        if identity_runtime_owner
            .is_some_and(|owner| !owner.belongs_to_vm(process_bif_ctx.services.identity_domain()))
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let term_context = process_bif_ctx
            .term_context
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        self.process.gates.expire_debugger_x_context();
        let process = &mut *self.process;
        let context = self
            .proc_ctx
            .as_deref_mut()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        Ok(term_context.with_current_scope(|heap| {
            callback(
                NativeLocalCallLoan {
                    process,
                    heap,
                    request,
                    published: false,
                },
                context,
            )
        }))
    }

    fn with_native_local_call_parts<R>(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        published: &mut bool,
        identity_runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        operation: impl FnOnce(
            &mut ProcessImpl,
            &mut ProcessBifCtx<'ctx>,
            &NativeLocalCallEntryRequest,
            &mut bool,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.process
            .validate_native_local_call_holder_for_owner(request, self.cur_module.owner())?;
        let process = &mut *self.process;
        let process_bif_ctx = self
            .proc_ctx
            .as_deref_mut()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        ProcessImpl::validate_native_local_call_context(
            request,
            &process.pid,
            process_bif_ctx,
            identity_runtime_owner,
        )?;
        if process_bif_ctx.lexical_semantics.is_none() {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(operation(process, process_bif_ctx, request, published))
    }
}

impl<'loan, 'dispatch, 'heap> NativeLocalCallContextLoan<'loan, 'dispatch, 'heap> {
    pub(super) fn dispatch_term_operation(
        &mut self,
        source: InstructionSource,
        opcode_debit: u32,
        operation: dreamvm_native_statepoint::TermControlOperation,
        success_ip: Option<usize>,
        failure_ip: Option<usize>,
    ) -> Result<NativeTermOperationDispatchOutcome, NativeLocalCallEntryRefusal> {
        let NativeLocalCallContextLoan {
            dispatcher,
            request,
            published,
            ..
        } = self;
        dispatcher.dispatch_native_term_operation(
            request,
            *published,
            source,
            opcode_debit,
            operation,
            success_ip,
            failure_ip,
        )
    }

    pub(super) fn dispatch_call_ext(
        &mut self,
        source: InstructionSource,
        success_ip: usize,
        opcode_debit: u32,
    ) -> Result<NativeCallExtDispatchOutcome, NativeLocalCallEntryRefusal> {
        let NativeLocalCallContextLoan {
            dispatcher,
            request,
            published,
            ..
        } = self;
        dispatcher.dispatch_native_call_ext(
            request,
            *published,
            source,
            success_ip,
            opcode_debit,
            None,
        )
    }

    #[cfg(feature = "prepared-effect-loop-jit")]
    #[doc(hidden)]
    pub fn dispatch_prepared_call_ext(
        &mut self,
        source: InstructionSource,
        success_ip: usize,
        opcode_debit: u32,
        prepared_scope: &mut NativePreparedCountersAddScope<'_>,
    ) -> Result<NativePreparedCallExtOutcome, NativeLocalCallEntryRefusal> {
        let NativeLocalCallContextLoan {
            dispatcher,
            request,
            published,
            ..
        } = self;
        prepared_scope.begin_call();
        let outcome = dispatcher.dispatch_native_call_ext(
            request,
            *published,
            source,
            success_ip,
            opcode_debit,
            Some(prepared_scope),
        )?;
        Ok(match outcome {
            NativeCallExtDispatchOutcome::Completed { next_ip }
                if prepared_scope.current_call_applied() =>
            {
                NativePreparedCallExtOutcome::PreparedCompleted { next_ip }
            }
            NativeCallExtDispatchOutcome::Completed { next_ip } => {
                NativePreparedCallExtOutcome::Completed { next_ip }
            }
            NativeCallExtDispatchOutcome::Handoff { pending } => {
                NativePreparedCallExtOutcome::Handoff { pending }
            }
            NativeCallExtDispatchOutcome::Pending(error) => {
                NativePreparedCallExtOutcome::Pending(error)
            }
        })
    }

    fn with_parts<R>(
        &mut self,
        operation: impl FnOnce(
            &mut ProcessImpl,
            &mut ProcessBifCtx<'heap>,
            &NativeLocalCallEntryRequest,
            &mut bool,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.dispatcher.with_native_local_call_parts(
            self.request,
            &mut self.published,
            self.identity_runtime_owner,
            operation,
        )
    }

    pub(super) fn with_process<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.with_parts(|process, _context, _request, _published| operation(process))
    }

    pub(super) fn with_process_state<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl, &NativeLocalCallEntryRequest, &mut bool) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.with_parts(|process, _context, request, published| {
            operation(process, request, published)
        })
    }

    /// Publish a generated source poll as the original Dispatcher budget
    /// yield. The current source remains unexecuted and is charged again in
    /// the next quantum, matching `Dispatcher::run_in_place`.
    #[cfg(feature = "prepared-effect-loop-jit")]
    pub(super) fn publish_budget_yield(
        &mut self,
        source: InstructionSource,
        receipt: NativePreparedEffectLoopSourceReceipt,
    ) -> Result<Result<(), InterpError>, NativeLocalCallEntryRefusal> {
        let source_ip = source.offset.index();
        if receipt.slot_steps_after != receipt.slot_steps_before.saturating_add(1)
            || self.dispatcher.slot_steps != receipt.slot_steps_after
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (valid, result) = self.with_parts(|process, context, request, _published| {
            let valid = process.ip == source_ip
                && process.fcalls == receipt.fcalls
                && process
                    .native_local_call
                    .active
                    .as_ref()
                    .is_some_and(|state| {
                        state.generation == request.generation
                            && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                            && state.source == source
                            && state.paid == Some(receipt.paid_debit)
                    });
            if !valid {
                return (false, Ok(()));
            }

            process.ip = source_ip;
            process.fcalls = receipt.fcalls;
            process.native_local_call.active = None;
            let receive_candidate_active = process.has_active_resident_receive_candidate();
            let result = if !receive_candidate_active {
                let caller_erl_pid = &process.pid;
                drain_signals(context, caller_erl_pid)
            } else {
                Ok(())
            };
            (true, result)
        })?;
        if !valid {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        self.dispatcher.slot_steps = receipt.slot_steps_after;
        if result.is_ok() {
            self.dispatcher.save_dispatch_module();
        }
        Ok(result)
    }

    pub(super) fn with_term_context<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl, &dreamvm_process::ProcessTermContext<'_>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.with_parts(|process, context, _request, _published| {
            let terms = context
                .term_context
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            Ok(operation(process, terms))
        })?
    }

    pub(super) fn with_term_lexical_context<R>(
        &mut self,
        operation: impl FnOnce(
            &mut ProcessImpl,
            &dreamvm_process::ProcessTermContext<'_>,
            &mut PreparedLexicalSemanticWorkspace,
            &mut bool,
            &mut usize,
            &NativeLocalCallEntryRequest,
            &mut bool,
            &dreamvm_term::SchedulerTermLease,
            &dreamvm_term::VmIdentityDomain,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.with_parts(|process, context, request, published| {
            let terms = context
                .term_context
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            let lexical = context
                .lexical_semantics
                .as_mut()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            let identity_domain = context.services.identity_domain();
            let result = context.resident_ops.with_term_domain_lease(|lease| {
                operation(
                    process,
                    terms,
                    lexical.workspace,
                    lexical.read_used_this_lease,
                    lexical.zero_charge_lexical_root_admissions,
                    request,
                    published,
                    lease,
                    identity_domain,
                )
            });
            Ok(result)
        })?
    }
}

impl Drop for NativeLocalCallContextLoan<'_, '_, '_> {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        let dispatcher = &mut *self.dispatcher;
        let request = self.request;
        let holder_is_original = {
            let process = &*dispatcher.process;
            let current_owner = dispatcher
                .cur_module
                .0
                .as_ref()
                .or(process.dispatch_module.as_ref());
            current_owner.is_some_and(|owner| {
                process
                    .validate_native_local_call_holder_for_owner(request, owner)
                    .is_ok()
            })
        };
        if !holder_is_original {
            return;
        }

        let process = &mut *dispatcher.process;
        let is_unresumed_request = process
            .native_local_call
            .active
            .as_ref()
            .is_some_and(|state| {
                state.resume == 0
                    && state.entry_ip == request.entry_ip
                    && state.arity == request.arity
                    && state.kind == request.kind
                    && state.entry_mode == request.entry_mode
            });
        if is_unresumed_request {
            process.native_local_call.active = None;
        }
    }
}

#[path = "selected_native_term_control.rs"]
mod term_control;
pub use term_control::{
    NativeTermControlInvocationEscape, NativeTermControlInvocationScope, NativeTermControlLoan,
    NativeTermControlResult, NativeTermControlStep, NativeTermReturnRequest,
};

impl ProcessImpl {
    /// Scalar test evidence from actual retained attachment owners.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_retained_native_integer_banks(
        &self,
    ) -> (usize, usize, usize, Option<ExecutionWord>) {
        let mut banks = 0;
        let mut parents = 0;
        let mut holes = 0;
        let mut word = None;
        let mut inspect = |bank: &NativeIntegerBank, active: usize, frame_words: u16| {
            banks += 1;
            parents += active;
            holes += active + usize::from(frame_words);
            if word.is_none() {
                word = bank.parents[..active]
                    .first()
                    .map(|parent| parent.y0)
                    .or_else(|| {
                        bank.y
                            .iter()
                            .enumerate()
                            .find(|(index, _)| bank.live_y & (1 << index) != 0)
                            .map(|(_, word)| *word)
                    });
            }
        };
        if let Some(attachment) = self.native_local_call.pending_external.as_ref()
            && let Some((bank, active)) = attachment.frozen_bank()
        {
            inspect(bank, active, attachment.state.as_ref().unwrap().frame_words);
        }
        for frame in &self.call_stack {
            if let Some(attachment) = frame.native_caller.as_ref()
                && let Some((bank, active)) = attachment.frozen_bank()
            {
                inspect(bank, active, attachment.state.as_ref().unwrap().frame_words);
            }
        }
        (banks, parents, holes, word)
    }

    /// Publish the actual frame-attached bank before a canonical frame walker.
    /// Storage is admitted at retention and preserved by stack growth owners.
    #[doc(hidden)]
    pub fn materialize_retained_native_caller(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        packet: &dreamvm_native_statepoint::OwnedIntegerRecursionStatepoints,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> bool {
        let pending_matches = self
            .native_local_call
            .pending_external
            .as_ref()
            .is_some_and(|attachment| {
                attachment.bank.is_some()
                    && attachment.state.as_ref().is_some_and(|state| {
                        state.generation == request.generation
                            && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    })
            });
        if pending_matches {
            let mut attachment = self.native_local_call.pending_external.take().unwrap();
            self.release_native_caller_reservation(&attachment);
            let mut state = attachment.state.take().unwrap();
            state.base_y = attachment.y_hole_start;
            assert_eq!(
                self.ip,
                state.source.offset.index(),
                "pending materialization precedes its effect"
            );
            assert!(self.native_local_call.active.is_none());
            let mut bank = attachment.bank.take().unwrap();
            let Instruction::CallExt { arity, .. } =
                state.owner.module().instructions[state.source.offset.index()]
            else {
                unreachable!("retained caller source");
            };
            bank.x[..arity as usize].copy_from_slice(&self.x_regs[..arity as usize]);
            bank.live_x = (1 << arity) - 1;
            let site = packet
                .verify_current_frame(
                    state.source,
                    INTEGER_RUNNING_X_WORDS,
                    INTEGER_CURRENT_Y_WORDS,
                )
                .expect("pending caller belongs to original packet");
            let frame = NativeIntegerFrame {
                x: bank.x.map(|word| native_integer_slot(word).unwrap()),
                y: bank.y.map(|word| native_integer_slot(word).unwrap()),
                frame_words: state.frame_words,
                parent_count: state.parents,
                source: state.source,
                resume: state.resume,
                reductions: self.fcalls,
                observed_epoch: state.observed,
            };
            self.native_local_call.active = Some(state);
            self.native_local_call.bank = Some(bank);
            NativeLocalCallLoan {
                process: self,
                heap,
                request,
                published: false,
            }
            .publish_integer_bank_before_instruction(packet, frame, site)
            .expect("pending caller has preadmitted materialization");
            if let Some(mut retirement) = attachment.retirement.take() {
                retirement.returned();
            }
            return true;
        }
        let Some(index) = self.call_stack.iter().position(|frame| {
            frame.native_caller.as_ref().is_some_and(|attachment| {
                attachment.bank.is_some()
                    && attachment.state.as_ref().is_some_and(|state| {
                        state.generation == request.generation
                            && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    })
            })
        }) else {
            return false;
        };
        let attachment = self.call_stack[index].native_caller.as_ref().unwrap();
        let state = attachment.state.as_ref().unwrap();
        let (base_y, base_calls, parents, frame_words) = (
            attachment.y_hole_start,
            state.base_calls,
            state.parents,
            state.frame_words,
        );
        assert_eq!(
            base_calls, index,
            "attachment follows its unpublished native parents"
        );
        let added_y = parents + usize::from(frame_words);
        let old_calls = self.call_stack.len();
        assert!(self.y_stack.len() >= base_y + added_y);
        assert!(
            self.call_stack.capacity() >= old_calls + self.native_local_call.retained_call_frames
        );
        let site = packet
            .verify_current_frame(
                state.source,
                INTEGER_RUNNING_X_WORDS,
                INTEGER_CURRENT_Y_WORDS,
            )
            .expect("retained successor belongs to the original packet");
        let bank = attachment.bank.as_ref().unwrap();
        let frame = NativeIntegerFrame {
            x: [NativeIntegerSlot::Nil; INTEGER_RUNNING_X_WORDS],
            y: [
                native_integer_slot(bank.y[0]).unwrap(),
                native_integer_slot(bank.y[1]).unwrap(),
            ],
            frame_words,
            parent_count: parents,
            source: state.source,
            resume: state.source.offset.index() as u64 + 1,
            reductions: self.fcalls,
            observed_epoch: state.observed,
        };
        let mut attachment = self.call_stack[index].native_caller.take().unwrap();
        if attachment.bank.is_some() {
            self.native_local_call.retained_stack_caller_banks = self
                .native_local_call
                .retained_stack_caller_banks
                .checked_sub(1)
                .expect("retained_stack_caller_banks underflow");
        }
        self.release_native_caller_reservation(&attachment);
        let mut state = attachment.state.take().unwrap();
        let bank = attachment.bank.take().unwrap();
        let verified = packet
            .verify_parent_records(&bank.parents, parents as u32, bank.parents.len() as u32)
            .expect("attached parents remain packet-qualified after collection");
        let active = self.native_local_call.active.take();
        let active_bank = self.native_local_call.bank.take();
        let (old_y_top, old_stack_words, old_ip, old_fcalls) =
            (self.y_top, self.stack_words, self.ip, self.fcalls);
        // Append with the verified publisher, then splice into the original
        // extent. No callee X word or frame is overwritten while publishing.
        state.base_y = base_y;
        state.base_calls = old_calls;
        self.native_local_call.active = Some(state);
        NativeLocalCallLoan {
            process: self,
            heap,
            request,
            published: false,
        }
        .publish_before_instruction_impl(
            frame,
            &bank.parents[..parents],
            verified.actions(),
            site.debit(),
            site,
            false,
        )
        .expect("retained caller has preadmitted canonical materialization");
        self.call_stack[base_calls..].rotate_right(parents);
        if let Some(state) = self
            .native_local_call
            .pending_external
            .as_mut()
            .and_then(|attachment| attachment.state.as_mut())
        {
            // A pending caller is younger than this attached caller: its
            // canonical prefix includes this caller's actual return frame,
            // but not its own still-retained parents. The inserted older
            // parents must join that prefix before its publisher truncates it.
            assert!(
                state.base_calls > base_calls && state.base_calls <= old_calls,
                "pending caller prefix follows the materialized caller's return frame"
            );
            state.base_calls += parents;
        }
        for frame in &mut self.call_stack[base_calls + parents..] {
            if let Some(attachment) = frame.native_caller.as_mut()
                && let Some(state) = attachment.state.as_mut()
            {
                state.base_calls += parents;
            }
        }
        for frame in &mut self.call_stack[base_calls + parents..] {
            if let Some(sentinel) = frame.resident_ets_fold.as_mut() {
                sentinel.call_depth += parents;
            }
        }
        if let Some(entry) = self
            .gates
            .selected_completed_call_trace_entry_mut()
            .as_mut()
            && let Some(depth) = entry.trace_frame_depth.as_mut()
            && *depth > base_calls
        {
            *depth += parents;
        }
        if let Some(holder) = self.selected_call_trace.as_mut()
            && let SelectedCallTracePurpose::Return { frame_depth, .. } = &mut holder.purpose
            && *frame_depth > base_calls
        {
            *frame_depth += parents;
        }
        let mut ceiling = 0;
        for frame in &mut self.call_stack {
            let own = frame.debugger_saved_x.map_or(frame.caller_y_top, |saved| {
                frame.caller_y_top.max(saved.start + saved.live)
            });
            ceiling = ceiling.max(own);
            frame.retained_y_ceiling = ceiling;
        }
        let mut catch_ceiling = 0;
        for (catch, owner) in self
            .catch_stack
            .iter_mut()
            .zip(&mut self.module_catch_stack)
        {
            if catch.stack_depth as usize > base_calls {
                catch.stack_depth += parents as u32;
            }
            catch_ceiling = catch_ceiling.max(catch.y_stack_depth as usize);
            owner.retained_y_ceiling = catch_ceiling;
        }
        self.native_local_call.active = active;
        self.native_local_call.bank = active_bank;
        if let Some(state) = self.native_local_call.active.as_mut() {
            state.base_calls += parents;
        }
        self.y_top = old_y_top;
        self.stack_words = old_stack_words;
        self.ip = old_ip;
        self.fcalls = old_fcalls;
        // The scheduler retires its existing parked executable owner after the
        // heap lender ends. This consumed attachment no longer retires it here.
        if let Some(mut retirement) = attachment.retirement.take() {
            retirement.returned();
        }
        true
    }

    /// Whether canonical frame observation must publish retained caller banks.
    #[doc(hidden)]
    pub fn has_retained_native_callers(&self) -> bool {
        self.native_local_call
            .pending_external
            .as_ref()
            .is_some_and(|attachment| attachment.bank.is_some())
            || self.native_local_call.retained_stack_caller_banks != 0
    }

    pub(super) fn release_native_caller_reservation(
        &mut self,
        attachment: &NativeExternalCallerAttachment,
    ) {
        if let Some((_, parents)) = attachment.frozen_bank() {
            self.native_local_call.retained_call_frames -= parents;
        }
    }

    pub(super) fn visit_frozen_native_banks(
        &self,
        mut visit: impl FnMut(&NativeIntegerBank, usize),
    ) {
        if let Some((bank, parents)) = self.native_local_call.frozen_bank() {
            visit(bank, parents);
        }
        if let Some(attachment) = self.native_local_call.pending_external.as_ref()
            && let Some((bank, parents)) = attachment.frozen_bank()
        {
            visit(bank, parents);
        }
        if self.native_local_call.retained_stack_caller_banks != 0 {
            for frame in &self.call_stack {
                if let Some(attachment) = frame.native_caller.as_ref()
                    && let Some((bank, parents)) = attachment.frozen_bank()
                {
                    visit(bank, parents);
                }
            }
        }
    }
}

#[cfg(test)]
mod call_ext_successor_tests {
    use super::{NativeLocalCallEntryRefusal, checked_call_ext_successor};

    #[test]
    fn wrong_successor_refuses_before_call_ext_effect() {
        let mut effect_called = false;
        let result = checked_call_ext_successor(17, 19).map(|_| {
            effect_called = true;
        });

        assert_eq!(result, Err(NativeLocalCallEntryRefusal::Publication));
        assert!(!effect_called, "successor validation must precede CallExt");
    }
}

#[cfg(test)]
mod deferred_history_debit_tests {
    use super::*;

    #[test]
    fn pre_body_history_yield_retains_original_native_debit() {
        // Constructed source-custody control, not native admission: execute the
        // actual dispatcher checkpoint before Send can inspect any payload.
        let module = crate::tests::activated_empty_test_module(
            "deferred_history_debit",
            vec![Instruction::Send],
            dreamvm_ir::LabelOffsets::new(),
        );
        let owner = ExecutionModuleOwner::activated(Arc::clone(&module));
        let source = InstructionSource {
            function: FunctionSourceIdentity {
                module: owner.module().semantic_identity(),
                entry: Label::NO_FAIL,
            },
            offset: InstructionOffset::new(0),
        };
        let state = |mode| NativeLocalCallState {
            owner: owner.dispatch_borrow(),
            generation: core::num::NonZeroU64::MIN,
            entry_ip: 0,
            arity: 0,
            kind: NativeLocalCallKind::Call,
            entry_mode: mode,
            base_y: 0,
            base_words: 0,
            base_calls: 0,
            capacity: 0,
            parents: 0,
            frame_words: 0,
            resume: 1,
            source,
            observed: 0,
            paid: Some(7),
            returned_x_clobber: false,
        };
        let table = dreamvm_bif_erlang::BifTable::new();
        let mut modes = vec![
            (false, NativeLocalCallEntryMode::Direct),
            (true, NativeLocalCallEntryMode::Direct),
        ];
        #[cfg(feature = "scoped-term-control-jit")]
        modes.push((false, NativeLocalCallEntryMode::TermControl));
        for (external, mode) in modes.drain(..) {
            let pid = dreamvm_term::VmIdentityDomain::new()
                .mint_pid(0, 0)
                .unwrap();
            let mut process =
                crate::Process::new_with_nil(pid, dreamvm_term::execution_word_proof().nil());
            process.module = Some(Arc::clone(&module));
            process.dispatch_module = Some(owner.shared_execution_handle());
            process.fcalls = 100;
            process.defer_saved_call_refresh();
            if external {
                let mut attachment = NativeExternalCallerAttachmentBox::try_new(None).unwrap();
                attachment.state = Some(state(mode));
                process.gates.note_native_state();
                process.native_local_call.pending_external = Some(attachment);
            } else {
                process.gates.note_native_state();
                process.native_local_call.active = Some(state(mode));
            }
            assert!(matches!(
                Dispatcher::new(&mut process, &module, &table, None).run_in_place(),
                Err(InterpError::Yielded { resume_ip: 0 }),
            ));
            assert_eq!(process.fcalls, 100);
            assert!(!process.gates.saved_call_refresh_pending());
            assert!(process.native_instruction_already_paid(0, &owner));
            let retained = if external {
                process
                    .native_local_call
                    .pending_external
                    .as_ref()
                    .unwrap()
                    .state
                    .as_ref()
                    .unwrap()
            } else {
                process.native_local_call.active.as_ref().unwrap()
            };
            assert_eq!(retained.generation, core::num::NonZeroU64::MIN);
            assert_eq!(retained.source, source);
            assert_eq!(retained.paid, Some(7));
            assert_eq!(retained.resume, 1);
        }
    }
}

/// A call site's function entry label and original dispatch policy, as one
/// non-zero word: the policy in the low byte (0 for none), the entry above it,
/// and a marker bit so that a recorded fact is never zero.
fn pack_entry_cost_fact(entry: u32, target: Option<dreamvm_bif_erlang::SavedCallDispatch>) -> u64 {
    use dreamvm_bif_erlang::SavedCallDispatch as D;
    let code = match target {
        None => 0,
        Some(D::Unclassified) => 1,
        Some(D::Ordinary) => 2,
        Some(D::Heavy) => 3,
        Some(D::YieldInstruction) => 4,
    };
    (1 << 63) | (u64::from(entry) << 8) | code
}

fn unpack_entry_cost_fact(word: u64) -> (u32, Option<dreamvm_bif_erlang::SavedCallDispatch>) {
    use dreamvm_bif_erlang::SavedCallDispatch as D;
    let target = match word & 0xff {
        1 => Some(D::Unclassified),
        2 => Some(D::Ordinary),
        3 => Some(D::Heavy),
        4 => Some(D::YieldInstruction),
        _ => None,
    };
    (((word >> 8) & 0xffff_ffff) as u32, target)
}

#[cfg(test)]
mod retained_bank_root_tests {
    use super::*;

    #[test]
    fn active_pending_and_attached_banks_share_exact_writable_roots() {
        // Constructed root-owner invariants only. This does not mock bytecode
        // execution, code admission, a collector, or an executable return.
        let proof = dreamvm_term::execution_word_proof();
        let module = crate::tests::activated_empty_test_module(
            "retained_bank_roots",
            vec![],
            dreamvm_ir::LabelOffsets::new(),
        );
        let owner = ExecutionModuleOwner::activated(module);
        let state = || NativeLocalCallState {
            owner: owner.dispatch_borrow(),
            generation: core::num::NonZeroU64::MIN,
            entry_ip: 0,
            arity: 1,
            kind: NativeLocalCallKind::Call,
            entry_mode: NativeLocalCallEntryMode::Direct,
            base_y: 0,
            base_words: 0,
            base_calls: 0,
            capacity: 4,
            parents: 1,
            frame_words: 1,
            resume: 1,
            source: InstructionSource {
                function: FunctionSourceIdentity {
                    module: owner.module().semantic_identity(),
                    entry: Label::NO_FAIL,
                },
                offset: InstructionOffset::new(0),
            },
            observed: 0,
            paid: None,
            returned_x_clobber: false,
        };
        let bank = || {
            let mut bank = NativeIntegerBank::try_new(4, proof.nil(), proof.non_value()).unwrap();
            bank.x[0] = proof.small(10).unwrap();
            bank.x[1] = proof.non_value();
            bank.y[0] = proof.small(20).unwrap();
            bank.parents[0].y0 = proof.small(30).unwrap();
            bank.live_x = 1;
            bank.live_y = 1;
            bank.frozen = true;
            bank
        };
        let attachment = || {
            let mut attachment = NativeExternalCallerAttachmentBox::try_new(None).unwrap();
            attachment.state = Some(state());
            attachment.bank = Some(bank());
            attachment
        };
        let pid = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(0, 0)
            .unwrap();
        let mut process = crate::Process::new_with_nil(pid, proof.nil());
        process.native_local_call.active = Some(state());
        process.native_local_call.bank = Some(bank());
        process.native_local_call.pending_external = Some(attachment());
        process.push_return_frame(ReturnFrame {
            return_ip: 0,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            return_trace: None,
            resident_ets_fold: None,
            retained_y_ceiling: 0,
            debugger_saved_x: None,
            native_caller: Some(attachment()),
        });
        process.native_local_call.retained_call_frames = 2;
        let lifecycle = InterpreterExecutionRootLifecycle::Running {
            x_extent: 0,
            y_extent: 0,
        };
        let counts = process.execution_root_counts(lifecycle, false);
        for role in [
            InterpreterExecutionRootRole::NativeIntegerX,
            InterpreterExecutionRootRole::NativeIntegerY,
            InterpreterExecutionRootRole::NativeIntegerParent,
        ] {
            assert_eq!(counts.get(role), 3);
        }
        let mut visited = 0;
        process.visit_execution_roots_mut(
            lifecycle,
            |role, word| {
                if matches!(
                    role,
                    InterpreterExecutionRootRole::NativeIntegerX
                        | InterpreterExecutionRootRole::NativeIntegerY
                        | InterpreterExecutionRootRole::NativeIntegerParent
                ) {
                    visited += 1;
                    *word = proof.small(99).unwrap();
                }
            },
            |_, _, _, _, _| {},
            |_, _, _, _| {},
            |_, _, _, _| {},
            |_, _, _, _, _| {},
            |_, _, _, _, _, _| {},
        );
        assert_eq!(visited, 9);
        process.visit_frozen_native_banks(|bank, parents| {
            assert_eq!(parents, 1);
            assert_eq!(bank.x[0], proof.small(99).unwrap());
            assert_eq!(bank.y[0], proof.small(99).unwrap());
            assert_eq!(bank.parents[0].y0, proof.small(99).unwrap());
            assert_eq!(bank.x[1], proof.non_value());
            assert_eq!(bank.y[1], proof.non_value());
        });
        drop(process.pop_return_frame());
        assert_eq!(process.native_local_call.retained_call_frames, 1);
    }
}

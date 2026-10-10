//! Accepted local-call handoff and the original interpreter's integer lender.
use super::*;
use dreamvm_ir::{ExecutionAction, FunctionSourceIdentity, InstructionOffset, InstructionSource};
use dreamvm_native_statepoint::{
    IntegerRecursionBeforeInstructionSite, IntegerRecursionInstructionDebit, StatepointLocation,
};
use std::sync::atomic::AtomicU64;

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
    ) -> bool;
}

/// Canonical scalar value of one selected integer slot.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeIntegerSlot {
    /// A canonical signed small integer.
    Small(i64),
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
/// Typed current frame, with no heap word or owner capability.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeIntegerFrame {
    /// Complete selected X0 and X1 bank.
    pub x: [NativeIntegerSlot; 2],
    /// Selected current Y0 slot.
    pub y: [NativeIntegerSlot; 1],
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
/// Exact accepted local call. This retains its original callable owner.
#[doc(hidden)]
pub struct NativeLocalCallEntryRequest {
    owner: ExecutionModuleDispatchBorrow,
    generation: core::num::NonZeroU64,
    entry_ip: usize,
    arity: u32,
    kind: NativeLocalCallKind,
    return_resume: bool,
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
    /// Argument prefix admitted by the original local call.
    pub fn arity(&self) -> u32 {
        self.arity
    }
}
#[derive(Default)]
pub(super) struct NativeLocalCallControl {
    next: Option<core::num::NonZeroU64>,
    active: Option<NativeLocalCallState>,
    pending_external: Option<NativeExternalCallerAttachmentBox>,
    external_spare: Option<NativeExternalCallerAttachmentBox>,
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
    fn try_new(
        retirement: Box<dyn NativeExternalCallerRetirement>,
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
            successor: None,
            retirement: Some(retirement),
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
    pub(super) successor: Option<InstructionSource>,
    retirement: Option<Box<dyn NativeExternalCallerRetirement>>,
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
    base_y: usize,
    base_words: usize,
    base_calls: usize,
    capacity: usize,
    parents: usize,
    frame_words: u16,
    resume: u64,
    source: InstructionSource,
    observed: u64,
    paid: Option<u32>,
    returned_x_clobber: bool,
}
/// Scoped lender of the original interpreter and its current term owner.
#[doc(hidden)]
pub struct NativeLocalCallLoan<'loan, 'heap, P: SchedulingPolicy> {
    process: &'loan mut ProcessImpl<P>,
    scope: &'loan mut dreamvm_gc::ProcessTermScope<'heap>,
    request: &'loan NativeLocalCallEntryRequest,
    published: bool,
}
impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Lend only the accepted original call under the scheduler's current scope.
    #[doc(hidden)]
    pub fn with_native_local_call_entry<R>(
        &mut self,
        request: &NativeLocalCallEntryRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        callback: impl FnOnce(NativeLocalCallLoan<'_, '_, P>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.validate_native_local_call_entry(request)?;
        Ok(callback(NativeLocalCallLoan {
            process: self,
            scope,
            request,
            published: false,
        }))
    }
    fn validate_native_local_call_entry(
        &self,
        request: &NativeLocalCallEntryRequest,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let state = self
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if state.generation != request.generation
            || !request.owner.same_owner(
                self.dispatch_module
                    .as_ref()
                    .ok_or(NativeLocalCallEntryRefusal::Stale)?,
            )
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || self.ip != state.source.offset.index()
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(())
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
        if let Some(spare) = &mut self.native_local_call.external_spare {
            spare.retirement = Some(retirement);
        } else {
            self.native_local_call.external_spare =
                Some(NativeExternalCallerAttachmentBox::try_new(retirement)?);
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
        state.paid = None;
        state.returned_x_clobber = true;
        let request = NativeLocalCallEntryRequest {
            owner: state.owner.shared_dispatch_borrow(),
            generation: state.generation,
            entry_ip: state.entry_ip,
            arity: state.arity,
            kind: state.kind,
            return_resume: true,
        };
        self.native_local_call.active = Some(state);
        if let Some(mut retirement) = attachment.retirement.take() {
            retirement.returned();
        }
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
                    state.source.offset.index() == self.ip
                        && owner.is_some_and(|owner| state.owner.same_owner(owner))
                });
        if !retain {
            drop(self.native_local_call.pending_external.take());
        }
    }
    pub(super) fn commit_native_external_caller(
        &mut self,
        owner: &ExecutionModuleOwner,
        ip: usize,
        tail: bool,
    ) -> Option<NativeExternalCallerAttachmentBox> {
        let matches = self
            .native_local_call
            .pending_external
            .as_ref()
            .and_then(|attachment| attachment.state.as_ref())
            .is_some_and(|state| {
                state.source.offset.index() == ip && state.owner.same_owner(owner)
            });
        if !matches {
            return None;
        }
        let attachment = self.native_local_call.pending_external.take();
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
    pub(super) fn consume_native_instruction_debit(&mut self, ip: usize) {
        if let Some(state) = self
            .native_local_call
            .pending_external
            .as_mut()
            .and_then(|attachment| attachment.state.as_mut())
            && state.source.offset.index() == ip
        {
            state.paid = None;
        }
        if self
            .native_local_call
            .active
            .as_ref()
            .is_some_and(|state| state.source.offset.index() == ip)
        {
            self.native_local_call.active = None;
        }
    }
}
impl<P: SchedulingPolicy> Dispatcher<'_, '_, P> {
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
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return Ok(DispatchStep::Continue);
        };
        let Some(probe) = ctx.native_local_entry_probe else {
            return Ok(DispatchStep::Continue);
        };
        // The selected product accepts only Small arguments at a fresh entry.
        // Read them through the original current lender before service work or
        // allocating a request. This grants no native eligibility or binding.
        if !(1..=2).contains(&arity) {
            return Ok(DispatchStep::Continue);
        }
        let Some(terms) = ctx.term_context else {
            return Ok(DispatchStep::Continue);
        };
        for index in 0..u16::try_from(arity).expect("the selected entry arity is bounded") {
            let Ok(word) = self.process.resident_process_word(Register::X(index)) else {
                return Ok(DispatchStep::Continue);
            };
            let mut small = false;
            if terms
                .with_term_ref(word, &mut |term| small = term.as_small().is_some())
                .is_err()
                || !small
            {
                return Ok(DispatchStep::Continue);
            }
        }
        let ExecutionModuleOwnerKind::Callable(callable) = &self.cur_module.owner().record.kind
        else {
            return Ok(DispatchStep::Continue);
        };
        let owner = self.cur_module.owner().dispatch_borrow();
        let Some(function) = owner.function_at_ip(target_ip) else {
            return Ok(DispatchStep::Continue);
        };
        if function.arity != arity
            || !probe.should_nominate(callable, target_ip, arity, self.bif_table)
        {
            return Ok(DispatchStep::Continue);
        }
        // Observe the epoch before the canonical rows. A later publication
        // either appears under this read guard or invalidates the observed epoch.
        let observed = self.process.code_load_epoch().load();
        let Some(vm) = self.proc_ctx.as_deref().and_then(|ctx| ctx.vm_registries) else {
            return Ok(DispatchStep::Continue);
        };
        let sessions = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let call_routes = sessions.0.values().any(|registry| {
            !registry.meta_patterns.is_empty()
                || registry
                    .selected_tracees
                    .get(&self.process.pid)
                    .is_some_and(|(flags, _, _)| flags & dreamvm_trace::flags::TRACE_CALLS != 0)
        });
        let profiles = vm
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
        drop(sessions);
        if call_routes
            || profiles
            || self.process.trace_flags & dreamvm_trace::flags::TRACE_CALLS != 0
        {
            return Ok(DispatchStep::Continue);
        }
        let generation = self
            .process
            .native_local_call
            .next
            .unwrap_or(core::num::NonZeroU64::MIN);
        let Some(next) = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
        else {
            return Ok(DispatchStep::Continue);
        };
        self.process.native_local_call.next = Some(next);
        let source = InstructionSource {
            function: FunctionSourceIdentity {
                module: owner.module().semantic_identity(),
                entry: function.entry,
            },
            offset: InstructionOffset::new(target_ip),
        };
        self.process.native_local_call.active = Some(NativeLocalCallState {
            owner: owner.shared_dispatch_borrow(),
            generation,
            entry_ip: target_ip,
            arity,
            kind,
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
        Err(InterpError::NativeLocalCallEntryRequested(
            NativeLocalCallEntryRequest {
                owner,
                generation,
                entry_ip: target_ip,
                arity,
                kind,
                return_resume: false,
            },
        ))
    }
}
impl<P: SchedulingPolicy> NativeLocalCallLoan<'_, '_, P> {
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
        attachment.state = self.process.native_local_call.active.take();
        attachment.successor = action.target.map(|target| target.source());
        self.process.native_local_call.pending_external = Some(attachment);
        Ok(())
    }
    /// Borrow the exact original callable owner during this loan.
    pub fn callable(&self) -> &CallableGenerationLease {
        self.request.callable()
    }
    /// Borrow the VM epoch until this invocation loan ends.
    pub fn code_epoch(&self) -> &AtomicU64 {
        self.process.code_load_epoch().as_atomic()
    }
    /// Current original slot budget, including the accepted call debit.
    pub fn reductions(&self) -> i32 {
        self.process.fcalls
    }
    fn read(
        &mut self,
        word: ProcessWord,
    ) -> Result<NativeIntegerSlot, NativeLocalCallEntryRefusal> {
        if word == self.scope.non_value() {
            return Ok(NativeIntegerSlot::NonValue);
        }
        self.scope
            .with_term_ref(word, |value| {
                if let Some(small) = value.as_small() {
                    Some(NativeIntegerSlot::Small(small))
                } else if value.is_nil() {
                    Some(NativeIntegerSlot::Nil)
                } else {
                    None
                }
            })
            .map_err(|_| NativeLocalCallEntryRefusal::Slot)?
            .ok_or(NativeLocalCallEntryRefusal::Slot)
    }
    fn word(&self, slot: NativeIntegerSlot) -> Result<ProcessWord, NativeLocalCallEntryRefusal> {
        match slot {
            NativeIntegerSlot::Small(value) => self
                .scope
                .small(value)
                .map_err(|_| NativeLocalCallEntryRefusal::Slot),
            NativeIntegerSlot::Nil => Ok(self.scope.nil()),
            NativeIntegerSlot::NonValue => Ok(self.scope.non_value()),
        }
    }
    /// Project canonical current integer slots without exporting words.
    ///
    /// # Errors
    /// Rejects a stale entry or a slot that cannot be projected as a canonical
    /// integer, nil or nonvalue under the original term scope.
    pub fn frame(&mut self) -> Result<NativeIntegerFrame, NativeLocalCallEntryRefusal> {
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
        let x0 = self
            .process
            .resident_process_word(Register::X(0))
            .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
        let x1 = self
            .process
            .resident_process_word(Register::X(1))
            .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
        let x = [
            self.read(x0)?,
            if returned_x_clobber || (resume == 0 && self.request.arity < 2) {
                NativeIntegerSlot::Nil
            } else {
                self.read(x1)?
            },
        ];
        let y = if frame_words == 0 {
            [NativeIntegerSlot::NonValue]
        } else {
            let word = self
                .process
                .resident_process_word(Register::Y(0))
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
            [self.read(word)?]
        };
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
            .and_then(|value| value.checked_add(1))
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        let calls = state
            .base_calls
            .checked_add(capacity)
            .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .y_stack
            .try_reserve(y.saturating_sub(self.process.y_stack.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .call_stack
            .try_reserve(calls.saturating_sub(self.process.call_stack.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .x_regs
            .try_reserve(2usize.saturating_sub(self.process.x_regs.len()))
            .map_err(|_| NativeLocalCallEntryRefusal::Allocation)?;
        self.process
            .native_local_call
            .active
            .as_mut()
            .expect("original entry is retained")
            .capacity = capacity;
        Ok(())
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
        parents: &[NativeIntegerParent],
        actions: impl Iterator<Item = &'actions ExecutionAction>,
        debit: IntegerRecursionInstructionDebit,
        site: &IntegerRecursionBeforeInstructionSite,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let module = self.request.owner.module();
        if frame.source != site.source()
            || debit != site.debit()
            || frame.source.function.module != module.semantic_identity()
            || frame.source.offset.index() >= module.instructions.len()
            || frame.frame_words != site.frame_words()
            || frame.frame_words > 1
            || frame.parent_count != parents.len()
            || parents.len() > state.capacity
            || frame.resume != frame.source.offset.index() as u64 + 1
            || frame.reductions > self.process.fcalls
            || frame.observed_epoch != state.observed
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
                paid != P::CostModel::cost(&module.instructions[frame.source.offset.index()])
            })
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let x = [self.word(frame.x[0])?, self.word(frame.x[1])?];
        let y = self.word(frame.y[0])?;
        for root in site.roots() {
            let slot = match root.location {
                StatepointLocation::RunningXBank { index } if index < 2 => frame.x[index as usize],
                StatepointLocation::ActivationWordSpill { word: 0, .. } => frame.y[0],
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            };
            if slot == NativeIntegerSlot::NonValue {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        }
        let mut count = 0;
        let mut actions = actions;
        for parent in parents {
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
                || !matches!(parent.y0, NativeIntegerSlot::Small(_))
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            self.word(parent.y0)?;
            count += 1;
        }
        if count != parents.len() || actions.next().is_some() {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (base_y, base_words, base_calls) = (state.base_y, state.base_words, state.base_calls);
        let top = base_y + parents.len() + usize::from(frame.frame_words);
        if self.process.y_stack.capacity() < top
            || self.process.call_stack.capacity() < base_calls + parents.len()
            || self.process.x_regs.capacity() < 2
        {
            return Err(NativeLocalCallEntryRefusal::Allocation);
        }
        // All fallible checks and growth admission precede this publication.
        self.process
            .x_regs
            .resize(self.process.x_regs.len().max(2), self.process.nil_word);
        self.process.x_regs[0] = x[0];
        self.process.x_regs[1] = x[1];
        for word in self.process.x_regs.iter_mut().skip(2) {
            *word = self.process.nil_word;
        }
        self.process
            .y_stack
            .resize(self.process.y_stack.len().max(top), self.process.nil_word);
        self.process.call_stack.truncate(base_calls);
        for (index, parent) in parents.iter().enumerate() {
            self.process.y_stack[base_y + index] = self
                .word(parent.y0)
                .expect("scalar validated before publication");
            self.process.call_stack.push(ReturnFrame {
                return_ip: (parent.return_coordinate - 1) as usize,
                return_module: None,
                caller_y_top: base_y + index + 1,
                caller_stack_words: base_words + (index + 1) * 2,
                return_trace: None,
                resident_ets_fold: None,
                debugger_saved_x: None,
                native_caller: None,
            });
        }
        if frame.frame_words != 0 {
            self.process.y_stack[top - 1] = y;
        }
        for word in self.process.y_stack.iter_mut().skip(top) {
            *word = self.process.nil_word;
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
        self.published = true;
        Ok(())
    }
    /// Publish a completed native return into the ordinary return consumer.
    ///
    /// # Errors
    /// Rejects a noninteger result, increased reduction budget, invalid scalar,
    /// stale entry or missing preadmitted result storage.
    pub fn publish_return(
        &mut self,
        result: NativeIntegerSlot,
        reductions: i32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if !matches!(result, NativeIntegerSlot::Small(_)) || reductions > self.process.fcalls {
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
        self.process.call_stack.truncate(base_calls);
        self.process.fcalls = reductions;
        self.process.direct_tail_return_pending = true;
        self.process.native_local_call.active = None;
        self.published = true;
        Ok(())
    }
}
impl<P: SchedulingPolicy> Drop for NativeLocalCallLoan<'_, '_, P> {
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

/// Result of one original scoped term operation, without a second term bank.
#[doc(hidden)]
pub enum NativeTermControlResult {
    /// The original process owns the next instruction coordinate.
    Completed { next_ip: usize },
    /// The original request or terminal error escapes without replaying work.
    Pending(InterpError),
    /// A completed map point repeats its original opcode and retained cursor.
    RepeatOriginalOpcode,
    /// Original heap admission requests collection before this instruction.
    HeapCheckPending,
    /// Return continues through the original native terminal publication.
    Return,
}

impl<P: SchedulingPolicy> NativeLocalCallLoan<'_, '_, P> {
    /// Consume one exact term-control site under the original process heap loan.
    ///
    /// The caller qualifies its sealed source, poll and debit obligation before
    /// entry. This method neither charges another opcode nor publishes a native
    /// continuation. Pending requests retain the original holder and progress.
    ///
    /// # Errors
    /// Refuses a foreign source, wrong primitive or active semantic barrier
    /// before executing the operation.
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "original site and lender inputs preserve move-only escape custody"
    )]
    pub fn consume_term_control_site(
        &mut self,
        site: &dreamvm_native_statepoint::TermControlSite,
        workspace: &PreparedLexicalSemanticWorkspace,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::TermBuildAtomResolver,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::{TermControlFlow, TermControlOperation as Operation};
        let TermControlFlow::Operation { operation, .. } = site.flow else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.published
            || state.generation != self.request.generation
            || !Arc::ptr_eq(&state.owner.0, &self.request.owner.0)
            || site.source.function != state.source.function
            || site.source.offset.index() != self.process.ip
            || !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !self
                .request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
            || !lease.belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let owner = self.request.owner.shared_dispatch_borrow();
        let instruction = owner
            .module()
            .instructions
            .get(self.process.ip)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        // Validate the complete primitive family before any source or destination
        // mutation. The plan names operations, never supplies alternate operands.
        if !matches!(
            (operation, instruction),
            (Operation::Move, Instruction::Move { .. })
                | (Operation::MapTest, Instruction::IsMap { .. })
                | (
                    Operation::TupleTest,
                    Instruction::IsTuple { .. }
                        | Instruction::TestArity { .. }
                        | Instruction::IsTaggedTuple { .. }
                )
                | (
                    Operation::TupleProjection,
                    Instruction::GetTupleElement { .. }
                )
                | (Operation::MapLookup, Instruction::GetMapElements { .. })
                | (
                    Operation::MapUpdate,
                    Instruction::PutMapAssoc { .. } | Instruction::PutMapExact { .. }
                )
                | (Operation::TupleConstruction, Instruction::PutTuple { .. })
                | (Operation::HeapCheck, Instruction::TestHeap { .. })
                | (Operation::Return, Instruction::Return)
        ) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        if operation == Operation::Return {
            return Ok(NativeTermControlResult::Return);
        }
        if let Instruction::TestHeap { heap_need, live } = instruction {
            self.process.record_gc_live(*live);
            if !dreamvm_gc::request_young_capacity(*heap_need as usize) {
                return Ok(NativeTermControlResult::HeapCheckPending);
            }
            self.process.ip += 1;
            return Ok(NativeTermControlResult::Completed {
                next_ip: self.process.ip,
            });
        }
        let terms = dreamvm_process::ProcessTermContext::new(self.scope);
        let result: Result<(), InterpError> = (|| {
            match instruction {
                Instruction::Move { src, dst } => {
                    let prepared = self.process.prepare_operand(
                        src,
                        *dst,
                        owner.shared_dispatch_borrow(),
                        self.process.ip,
                    )?;
                    self.process.publish_prepared_operand(prepared, *dst)?;
                    self.process.ip += 1;
                }
                Instruction::IsMap { fail, src } => {
                    let passed = with_lexical_operand(
                        src,
                        self.process,
                        owner.activated_module(),
                        &terms,
                        |term| {
                            term.class()
                                .map(|class| matches!(class, LexicalTermClass::Map { .. }))
                                .map_err(|_| InterpError::MalformedLexicalOperand)
                        },
                    )?;
                    self.process.ip = if passed {
                        self.process.ip + 1
                    } else {
                        if *fail == Label::NO_FAIL {
                            return Err(InterpError::GuardFailedNoBranch);
                        }
                        resolve_label(owner.module(), *fail)?
                    };
                }
                Instruction::IsTuple { fail, src }
                | Instruction::TestArity { fail, src, .. }
                | Instruction::IsTaggedTuple { fail, src, .. } => {
                    let passed = with_lexical_operand(
                        src,
                        self.process,
                        owner.activated_module(),
                        &terms,
                        |term| {
                            match instruction {
                            Instruction::IsTaggedTuple { arity, tag, .. } => term.is_tagged_tuple(*arity as usize, owner.atom(*tag)),
                            Instruction::TestArity { arity, .. } => term.class().map(|class| matches!(class, LexicalTermClass::Tuple { arity: actual } if actual == *arity as usize)),
                            _ => term.class().map(|class| matches!(class, LexicalTermClass::Tuple { .. })),
                        }.map_err(|_| InterpError::MalformedLexicalOperand)
                        },
                    )?;
                    self.process.ip = if passed {
                        self.process.ip + 1
                    } else {
                        if *fail == Label::NO_FAIL {
                            return Err(InterpError::GuardFailedNoBranch);
                        }
                        resolve_label(owner.module(), *fail)?
                    };
                }
                Instruction::GetTupleElement { src, index, dst } => {
                    self.process.selected_tuple_element_projection(
                        &terms,
                        owner.shared_dispatch_borrow(),
                        src,
                        *index as usize,
                        *dst,
                    )?;
                }
                Instruction::GetMapElements { fail, src, pairs } => {
                    match self
                        .process
                        .selected_get_map_elements(*fail, src, pairs, &owner)
                    {
                        Err(InterpError::GetMapElementsSettlementRequested { request }) => {
                            match self
                                .process
                                .try_settle_lexical_get_map_elements(request, &terms, lease)
                            {
                                Ok(result) => result.map_err(InterpError::from)?,
                                Err(request) => {
                                    return Err(InterpError::GetMapElementsSettlementRequested {
                                        request,
                                    });
                                }
                            }
                        }
                        result => result?,
                    }
                }
                Instruction::PutMapAssoc {
                    fail,
                    src,
                    dst,
                    live,
                    pairs,
                }
                | Instruction::PutMapExact {
                    fail,
                    src,
                    dst,
                    live,
                    pairs,
                } => {
                    let operation = if matches!(instruction, Instruction::PutMapAssoc { .. }) {
                        ResidentMapUpdateOperation::Assoc
                    } else {
                        ResidentMapUpdateOperation::Exact
                    };
                    match self.process.admit_selected_map_update(
                        operation, *fail, *live, src, *dst, pairs, false, &owner,
                    ) {
                        Err(InterpError::MapUpdateSettlementRequested { request }) => match self
                            .process
                            .try_settle_lexical_map_update(request, &terms, lease)
                        {
                            Ok(result) => result.map_err(InterpError::from)?,
                            Err(request) => {
                                return Err(InterpError::MapUpdateSettlementRequested { request });
                            }
                        },
                        Err(error) => return Err(error),
                        Ok(_) => return Err(MapUpdateSettlementFailure::StaleRequest.into()),
                    }
                }
                Instruction::PutTuple { dst, elements } => {
                    if self.process.resident_stateless_bif.is_some() {
                        return Err(ResidentStatelessBifFailure::StaleRequest.into());
                    }
                    let request = ResidentPutTupleRequest {
                        generation: self
                            .process
                            .next_resident_stateless_bif_generation
                            .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?,
                        resume_ip: self.process.ip,
                        destination: *dst,
                        arity: elements.len(),
                    };
                    if !self.process.try_running_put_tuple(
                        owner.activated_module(),
                        &request,
                        &terms,
                        lease,
                        identity_domain,
                        resolve_atom,
                    )? {
                        return Err(InterpError::PutTupleConstructionRequested { request });
                    }
                }
                _ => unreachable!("primitive family validated before scoped execution"),
            }
            Ok(())
        })();
        Ok(match result {
            Ok(())
                if self.process.ip == site.source.offset.index()
                    && matches!(operation, Operation::MapLookup | Operation::MapUpdate) =>
            {
                NativeTermControlResult::RepeatOriginalOpcode
            }
            Ok(()) => NativeTermControlResult::Completed {
                next_ip: self.process.ip,
            },
            Err(error) => NativeTermControlResult::Pending(error),
        })
    }
}

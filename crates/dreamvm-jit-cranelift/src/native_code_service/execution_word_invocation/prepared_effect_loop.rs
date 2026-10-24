//! Private ABI 2.1 invocation for one prepared BIF loop.
//!
//! The source plan and BIF capability remain in the original selected owner
//! scope. The generated body receives only scalar receipts and a pointer to
//! this invocation-local callback context.

use core::sync::atomic::{AtomicU64, Ordering};
use std::panic::{AssertUnwindSafe, catch_unwind};

use dreamvm_interp::{
    NativePreparedCountersAddScope, NativePreparedEffectLoopCalloutKind,
    NativePreparedEffectLoopCalloutOutcome, NativePreparedEffectLoopEntryReceipt,
    NativePreparedEffectLoopLoan, NativePreparedEffectLoopSourceReceipt,
};
use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiRequirement, AbiVersion};
use dreamvm_native_statepoint::{PreparedEffectLoopPlan, PreparedEffectLoopTarget};
use dreamvm_sched::{
    SelectedNativeContinuation, SelectedNativeOutcome, SelectedNativeRunLease,
    SelectedNativeRunResult, SelectedNativeScopedRunResult,
};

use crate::execution_word_lowering::prepared_effect_loop::{
    PreparedEffectLoopCodePrefix, PreparedEffectLoopFramePrefix, PreparedEffectLoopRuntimePrefix,
};

const CONTINUE: u32 = 0;
const TERMINAL: u32 = 1;
const PROTOCOL_FAILURE: u32 = u32::MAX;

#[expect(
    clippy::large_enum_variant,
    reason = "keep the selected invocation outcome inline without allocating during owner handoff"
)]
pub(crate) enum PreparedEffectLoopEntry {
    Refused,
    Entered(PreparedEffectLoopInvocationResult),
}

pub(crate) struct PreparedEffectLoopInvocationResult {
    pub(crate) status: u32,
    pub(crate) outcome: Option<NativePreparedEffectLoopCalloutOutcome>,
    pub(crate) panic: Option<Box<dyn std::any::Any + Send>>,
    #[cfg(test)]
    pub(crate) scope_retired_at_terminal: bool,
}

/// Keep only the original selected-call identity across an owner yield. The
/// generated body and its BIF capability have already retired; resume returns
/// to the Dispatcher at the exact source published by the owner.
pub(crate) struct PreparedEffectLoopYieldContinuation {
    request: dreamvm_interp::NativeLocalCallEntryRequest,
    _binding: super::super::CodeBindingLease,
}

pub(crate) fn enter_in_scope(
    scope: &mut dreamvm_sched::SelectedNativeRunScope<'_, '_, '_, '_>,
    request: dreamvm_interp::NativeLocalCallEntryRequest,
    binding: super::super::CodeBindingLease,
) -> SelectedNativeScopedRunResult {
    let Some(artifact) = binding.binding.artifact.as_ref() else {
        return finish_entry(PreparedEffectLoopEntry::Refused, request, binding);
    };
    let Some((plan, effect_bif)) = artifact.prepared_effect_loop_packet() else {
        return finish_entry(PreparedEffectLoopEntry::Refused, request, binding);
    };
    let Some(text) = artifact.text.as_deref() else {
        return finish_entry(PreparedEffectLoopEntry::Refused, request, binding);
    };
    if text.qualified_prepared_effect_loop_entry(plan).is_none() {
        return finish_entry(PreparedEffectLoopEntry::Refused, request, binding);
    }

    let source = request
        .callable()
        .module()
        .module()
        .metadata
        .source_identity;
    let entry_ip = request.entry_ip();
    let arity = request.arity();
    #[cfg(test)]
    let mut scope_entered = false;
    let entry = match scope.with_native_prepared_effect_loop_entry(
        &request,
        plan,
        effect_bif,
        |loan, effect_scope, code_epoch, trace_generation| {
            #[cfg(test)]
            {
                scope_entered = true;
            }
            invoke(
                Some(text),
                plan,
                loan,
                effect_scope,
                code_epoch,
                trace_generation,
                source,
                entry_ip,
                arity,
            )
        },
    ) {
        Ok(entry) => entry,
        Err(_) => PreparedEffectLoopEntry::Refused,
    };
    #[cfg(test)]
    let scope_retired_at_terminal = matches!(
        &entry,
        PreparedEffectLoopEntry::Entered(invocation)
            if invocation.scope_retired_at_terminal
    );
    #[cfg(test)]
    if scope_entered && !scope_retired_at_terminal {
        super::observation::record_prepared_scope_retirement(source, entry_ip, arity);
    }
    finish_entry(entry, request, binding)
}

impl SelectedNativeContinuation for PreparedEffectLoopYieldContinuation {
    fn invocation(&self) -> &dreamvm_interp::NativeLocalCallEntryRequest {
        &self.request
    }

    fn requires_process_term_context(&self) -> bool {
        true
    }

    fn resume_in_scope(
        self: Box<Self>,
        _scope: dreamvm_sched::SelectedNativeRunScope<'_, '_, '_, '_>,
    ) -> SelectedNativeScopedRunResult {
        #[cfg(test)]
        super::observation::record_prepared_resume(
            self.request
                .callable()
                .module()
                .module()
                .metadata
                .source_identity,
            self.request.entry_ip(),
            self.request.arity(),
        );
        SelectedNativeScopedRunResult::new(SelectedNativeOutcome::ContinueBytecode, Some(self))
    }

    fn resume<'store>(
        self: Box<Self>,
        lease: SelectedNativeRunLease<'store>,
    ) -> SelectedNativeRunResult<'store> {
        #[cfg(test)]
        super::observation::record_prepared_resume(
            self.request
                .callable()
                .module()
                .module()
                .metadata
                .source_identity,
            self.request.entry_ip(),
            self.request.arity(),
        );
        SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode)
    }
}

fn finish_entry(
    entry: PreparedEffectLoopEntry,
    request: dreamvm_interp::NativeLocalCallEntryRequest,
    binding: super::super::CodeBindingLease,
) -> SelectedNativeScopedRunResult {
    // Selected native execution defers provider retirement until the original
    // scheduler borrower is restored. Keep the binding in the result's
    // retirement slot for every non-yield terminal too.
    let retirement = Box::new(PreparedEffectLoopYieldContinuation {
        request,
        _binding: binding,
    });
    let PreparedEffectLoopEntry::Entered(invocation) = entry else {
        return SelectedNativeScopedRunResult::new(
            SelectedNativeOutcome::ContinueBytecode,
            Some(retirement),
        );
    };
    if let Some(payload) = invocation.panic {
        return SelectedNativeScopedRunResult::new(
            SelectedNativeOutcome::FrameworkPanic {
                payload,
                displaced: None,
            },
            Some(retirement),
        );
    }

    if invocation.status != TERMINAL {
        return SelectedNativeScopedRunResult::new(
            SelectedNativeOutcome::ProtocolFailure { displaced: None },
            Some(retirement),
        );
    }

    let Some(outcome) = invocation.outcome else {
        return SelectedNativeScopedRunResult::new(
            SelectedNativeOutcome::ProtocolFailure { displaced: None },
            Some(retirement),
        );
    };
    match outcome {
        NativePreparedEffectLoopCalloutOutcome::Completed { .. }
        | NativePreparedEffectLoopCalloutOutcome::Declined
        | NativePreparedEffectLoopCalloutOutcome::BeforeInstruction
        | NativePreparedEffectLoopCalloutOutcome::Handoff { pending: None } => {
            SelectedNativeScopedRunResult::new(
                SelectedNativeOutcome::ContinueBytecode,
                Some(retirement),
            )
        }
        NativePreparedEffectLoopCalloutOutcome::BudgetYield => {
            SelectedNativeScopedRunResult::new(SelectedNativeOutcome::Yield(retirement), None)
        }
        NativePreparedEffectLoopCalloutOutcome::Pending(error)
        | NativePreparedEffectLoopCalloutOutcome::Handoff {
            pending: Some(error),
        } => SelectedNativeScopedRunResult::new(
            SelectedNativeOutcome::Pending(error),
            Some(retirement),
        ),
        NativePreparedEffectLoopCalloutOutcome::ProtocolFailure
        | NativePreparedEffectLoopCalloutOutcome::Continue { .. } => {
            SelectedNativeScopedRunResult::new(
                SelectedNativeOutcome::ProtocolFailure { displaced: None },
                Some(retirement),
            )
        }
    }
}

struct CalloutContext<'call, 'scope, 'loan, 'dispatch, 'heap, 'term_scope, 'plan, 'brand> {
    loan: &'call mut NativePreparedEffectLoopLoan<
        'scope,
        'loan,
        'dispatch,
        'heap,
        'term_scope,
        'plan,
    >,
    effect_scope: &'call mut NativePreparedCountersAddScope<'brand>,
    source: dreamvm_ir::BeamSourceIdentity,
    entry_ip: usize,
    arity: u32,
    #[cfg(test)]
    scope_retired_at_terminal: bool,
    outcome: Option<NativePreparedEffectLoopCalloutOutcome>,
    panic: Option<Box<dyn std::any::Any + Send>>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn invoke<'borrow, 'scope, 'loan, 'dispatch, 'heap, 'term_scope, 'plan, 'brand>(
    text: Option<&crate::safe_artifact_loader::TextArtifact>,
    plan: &'plan PreparedEffectLoopPlan,
    loan: &'borrow mut NativePreparedEffectLoopLoan<
        'scope,
        'loan,
        'dispatch,
        'heap,
        'term_scope,
        'plan,
    >,
    effect_scope: &'borrow mut NativePreparedCountersAddScope<'brand>,
    code_epoch: &AtomicU64,
    trace_generation: &AtomicU64,
    source: dreamvm_ir::BeamSourceIdentity,
    entry_ip: usize,
    arity: u32,
) -> PreparedEffectLoopEntry
where
    'term_scope: 'heap,
    'heap: 'dispatch,
    'dispatch: 'loan,
    'heap: 'loan,
    'loan: 'scope,
    'dispatch: 'scope,
    'heap: 'scope,
    'scope: 'borrow,
    'loan: 'borrow,
    'dispatch: 'borrow,
    'heap: 'borrow,
    'plan: 'borrow,
    'brand: 'borrow,
{
    if loan.plan().fingerprint() != plan.fingerprint() {
        return PreparedEffectLoopEntry::Refused;
    }
    let Some(entry) = text.and_then(|text| text.qualified_prepared_effect_loop_entry(plan)) else {
        return PreparedEffectLoopEntry::Refused;
    };
    let Ok(receipt) = loan.entry_receipt() else {
        return PreparedEffectLoopEntry::Refused;
    };
    if !entry_receipt_matches(plan, receipt) {
        return PreparedEffectLoopEntry::Refused;
    }

    let mut callout_context = CalloutContext {
        loan,
        effect_scope,
        source,
        entry_ip,
        arity,
        #[cfg(test)]
        scope_retired_at_terminal: false,
        outcome: None,
        panic: None,
    };
    let runtime = PreparedEffectLoopRuntimePrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(2, 1),
            AbiLayout::of::<PreparedEffectLoopRuntimePrefix>(),
        ),
        callout: callout::<'borrow, 'scope, 'loan, 'dispatch, 'heap, 'term_scope, 'plan, 'brand>,
        code_epoch: core::ptr::from_ref(code_epoch),
        trace_generation: core::ptr::from_ref(trace_generation),
    };
    let code = PreparedEffectLoopCodePrefix {
        header: AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(2, 1),
            AbiLayout::of::<PreparedEffectLoopCodePrefix>(),
        ),
    };
    let capacity = receipt.capacity;
    let mut frame = PreparedEffectLoopFramePrefix {
        header: AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            AbiVersion::new(2, 1),
            AbiLayout::of::<PreparedEffectLoopFramePrefix>(),
        ),
        scope: core::ptr::from_mut(&mut callout_context).cast(),
        source_ordinal: receipt.ordinal,
        paid_debit: 0,
        slot_steps_before: receipt.slot_steps,
        slot_steps: receipt.slot_steps,
        fcalls: receipt.fcalls,
        counter: receipt.counter,
        logical_frame: encode_frame(receipt.frame),
        gc_live: encode_gc_live(receipt.gc_live),
        capacity_words: capacity.cap_words() as u64,
        occupied_words: capacity.occupied_words() as u64,
        base_stack_words: capacity.base_stack_words() as u64,
        young_pressure: u32::from(capacity.pressure()),
        yield_enabled: u32::from(receipt.yield_enabled),
        callout_kind: 0,
        expected_code_epoch: code_epoch.load(Ordering::Acquire),
        expected_trace_generation: trace_generation.load(Ordering::Acquire),
    };

    // SAFETY: the exact role-21 entry was selected from the sealed ABI-2.1
    // artifact for this plan. These stack prefixes match the provider's
    // committed geometry and remain live until the synchronous entry returns.
    // The only raw scope pointer reaches the typed callback below and never
    // escapes this invocation. Canonical Process X/Y words stay in the owner.
    let status = unsafe {
        let entry: unsafe extern "C" fn(
            *mut PreparedEffectLoopRuntimePrefix,
            *const PreparedEffectLoopCodePrefix,
            *mut PreparedEffectLoopFramePrefix,
        ) -> u32 = core::mem::transmute(entry.as_ptr());
        entry(&runtime as *const _ as *mut _, &code, &mut frame)
    };
    #[cfg(test)]
    super::observation::record_prepared_entry(source, entry_ip, arity);

    let mut outcome = callout_context.outcome.take();
    let panic = callout_context.panic.take();
    let status = if panic.is_some() {
        // Never let a framework panic look like a successful internal
        // continuation, even if the generated artifact returned zero.
        PROTOCOL_FAILURE
    } else if status == CONTINUE || outcome.is_none() {
        // The body returns only after a typed owner terminal. Zero is reserved
        // for a callback that is continuing inside the body, and every
        // nonzero return must have terminal custody already captured.
        outcome = Some(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
        PROTOCOL_FAILURE
    } else {
        status
    };
    let result = PreparedEffectLoopInvocationResult {
        status,
        outcome,
        panic,
        #[cfg(test)]
        scope_retired_at_terminal: callout_context.scope_retired_at_terminal,
    };
    PreparedEffectLoopEntry::Entered(result)
}

extern "C" fn callout<'call, 'scope, 'loan, 'dispatch, 'heap, 'term_scope, 'plan, 'brand>(
    raw_frame: *mut (),
) -> u32
where
    'term_scope: 'heap,
    'heap: 'dispatch,
    'dispatch: 'loan,
    'heap: 'loan,
    'loan: 'scope,
    'dispatch: 'scope,
    'heap: 'scope,
    'scope: 'call,
    'loan: 'call,
    'dispatch: 'call,
    'heap: 'call,
    'plan: 'call,
    'brand: 'call,
{
    if raw_frame.is_null() {
        return PROTOCOL_FAILURE;
    }

    // SAFETY: only the provider's closed boundary thunk calls this function,
    // passing the exact frame pointer supplied to the role-21 entry. Both the
    // frame and its invocation-local scope remain live for the synchronous
    // generated call. No pointer is retained after this function returns.
    let frame = unsafe { &mut *raw_frame.cast::<PreparedEffectLoopFramePrefix>() };
    if frame
        .header
        .check(AbiRequirement {
            kind: AbiKind::NATIVE_FRAME,
            minimum_version: AbiVersion::new(2, 1),
            minimum_layout: AbiLayout::of::<PreparedEffectLoopFramePrefix>(),
        })
        .is_err()
        || frame.scope.is_null()
    {
        return PROTOCOL_FAILURE;
    }

    // SAFETY: `invoke` stores a pointer to this exact stack context in the
    // frame immediately before entering the closed artifact. The generated
    // code does not mutate the scope pointer.
    let context = unsafe {
        &mut *frame.scope.cast::<CalloutContext<
            'call,
            'scope,
            'loan,
            'dispatch,
            'heap,
            'term_scope,
            'plan,
            'brand,
        >>()
    };
    let Ok(kind) = NativePreparedEffectLoopCalloutKind::try_from(frame.callout_kind) else {
        context.outcome = Some(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
        return PROTOCOL_FAILURE;
    };
    let Some(frame_state) = decode_frame(frame.logical_frame) else {
        context.outcome = Some(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
        return PROTOCOL_FAILURE;
    };
    let Some(gc_live) = decode_gc_live(frame.gc_live) else {
        context.outcome = Some(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
        return PROTOCOL_FAILURE;
    };
    let receipt = NativePreparedEffectLoopSourceReceipt {
        ordinal: frame.source_ordinal,
        paid_debit: frame.paid_debit,
        slot_steps_before: frame.slot_steps_before,
        slot_steps_after: frame.slot_steps,
        fcalls: frame.fcalls,
        counter: frame.counter,
        frame: frame_state,
        gc_live,
    };

    let dispatched = catch_unwind(AssertUnwindSafe(|| {
        context
            .loan
            .dispatch_callout(kind, receipt, context.effect_scope)
    }));
    let outcome = match dispatched {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(_refusal)) => {
            context.outcome = Some(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
            return PROTOCOL_FAILURE;
        }
        Err(payload) => {
            context.panic = Some(payload);
            return PROTOCOL_FAILURE;
        }
    };

    match outcome {
        NativePreparedEffectLoopCalloutOutcome::Continue { next_ip, refreshed } => {
            if !continue_route_matches(
                context.loan.plan(),
                kind,
                receipt.ordinal,
                next_ip,
                refreshed,
            ) {
                context.outcome = Some(NativePreparedEffectLoopCalloutOutcome::ProtocolFailure);
                return PROTOCOL_FAILURE;
            }
            if kind == NativePreparedEffectLoopCalloutKind::Effect {
                #[cfg(test)]
                super::observation::record_prepared_effect(
                    context.source,
                    context.entry_ip,
                    context.arity,
                );
            }
            write_refreshed_frame(frame, refreshed);
            CONTINUE
        }
        terminal => {
            #[cfg(test)]
            if !matches!(&terminal, NativePreparedEffectLoopCalloutOutcome::Declined) {
                super::observation::record_prepared_scope_retirement(
                    context.source,
                    context.entry_ip,
                    context.arity,
                );
                context.scope_retired_at_terminal = true;
            }
            if kind == NativePreparedEffectLoopCalloutKind::BudgetYield {
                #[cfg(test)]
                super::observation::record_prepared_budget_yield(
                    context.source,
                    context.entry_ip,
                    context.arity,
                );
            }
            context.outcome = Some(terminal);
            TERMINAL
        }
    }
}

fn continue_route_matches(
    plan: &PreparedEffectLoopPlan,
    kind: NativePreparedEffectLoopCalloutKind,
    ordinal: u32,
    next_ip: usize,
    refreshed: NativePreparedEffectLoopEntryReceipt,
) -> bool {
    let shape = plan.shape();
    let expected_ordinal = match kind {
        NativePreparedEffectLoopCalloutKind::Effect if ordinal == shape.effect_call => plan
            .sites()
            .get(ordinal as usize)
            .and_then(|site| site.success)
            .and_then(|target| match target {
                PreparedEffectLoopTarget::Site(ordinal) => Some(ordinal),
                PreparedEffectLoopTarget::OriginalExit => None,
            }),
        NativePreparedEffectLoopCalloutKind::AllocateMiss if ordinal == shape.allocate => plan
            .sites()
            .get(ordinal as usize)
            .and_then(|site| site.success)
            .and_then(|target| match target {
                PreparedEffectLoopTarget::Site(ordinal) => Some(ordinal),
                PreparedEffectLoopTarget::OriginalExit => None,
            }),
        NativePreparedEffectLoopCalloutKind::TailTransfer if ordinal == shape.backedge => {
            Some(plan.entry())
        }
        _ => None,
    };
    let Some(expected_ordinal) = expected_ordinal else {
        return false;
    };
    let Some(expected_site) = plan
        .sites()
        .get(expected_ordinal as usize)
        .filter(|site| site.ordinal == expected_ordinal)
    else {
        return false;
    };
    refreshed.ordinal == expected_ordinal
        && refreshed.frame == expected_site.pre_frame
        && next_ip == expected_site.source.offset.index()
}

fn write_refreshed_frame(
    frame: &mut PreparedEffectLoopFramePrefix,
    refreshed: NativePreparedEffectLoopEntryReceipt,
) {
    frame.fcalls = refreshed.fcalls;
    frame.counter = refreshed.counter;
    frame.slot_steps_before = refreshed.slot_steps;
    frame.slot_steps = refreshed.slot_steps;
    frame.logical_frame = encode_frame(refreshed.frame);
    frame.gc_live = encode_gc_live(refreshed.gc_live);
    frame.capacity_words = refreshed.capacity.cap_words() as u64;
    frame.occupied_words = refreshed.capacity.occupied_words() as u64;
    frame.base_stack_words = refreshed.capacity.base_stack_words() as u64;
    frame.young_pressure = u32::from(refreshed.capacity.pressure());
    frame.yield_enabled = u32::from(refreshed.yield_enabled);
}

fn entry_receipt_matches(
    plan: &PreparedEffectLoopPlan,
    receipt: NativePreparedEffectLoopEntryReceipt,
) -> bool {
    plan.sites().get(plan.entry() as usize).is_some_and(|site| {
        receipt.ordinal == plan.entry()
            && receipt.frame == site.pre_frame
            && receipt.frame == dreamvm_ir::FrameState::NoFrame
    })
}

fn encode_frame(frame: dreamvm_ir::FrameState) -> u32 {
    match frame {
        dreamvm_ir::FrameState::NoFrame => 0,
        dreamvm_ir::FrameState::Open { slots } => u32::from(slots),
    }
}

fn decode_frame(raw: u32) -> Option<dreamvm_ir::FrameState> {
    if raw == 0 {
        Some(dreamvm_ir::FrameState::NoFrame)
    } else {
        Some(dreamvm_ir::FrameState::Open {
            slots: u16::try_from(raw).ok()?,
        })
    }
}

fn encode_gc_live(live: Option<u16>) -> u32 {
    live.map_or(u32::MAX, u32::from)
}

fn decode_gc_live(raw: u32) -> Option<Option<u16>> {
    if raw == u32::MAX {
        Some(None)
    } else {
        Some(Some(u16::try_from(raw).ok()?))
    }
}

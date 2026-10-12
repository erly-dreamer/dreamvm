//! Physical contexts for the complete borrowed-loop product.
//!
//! The contexts carry only the original lender, source receipts, and typed
//! Small shadows. Canonical terms stay in the process X/Y roots.

use core::mem::offset_of;
use core::sync::atomic::AtomicU64;

use dreamvm_interp::{
    LatencyPolicy, NativeBorrowedLoopEntryReceipt, NativeBorrowedLoopExit,
    NativeBorrowedLoopInvocationScope, NativeBorrowedLoopSourceReceipt,
};
use dreamvm_ir::FrameState;
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::BorrowedLoopPlan;

/// Canonical effect callback. The source ordinal selects the one CallExt in
/// the sealed source plan; the source receipt and Small shadows are in frame.
pub(crate) type BorrowedLoopCallExtHelper =
    for<'runtime, 'code, 'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan> extern "C" fn(
        *const BorrowedLoopRuntimePrefix<'runtime>,
        *const BorrowedLoopCodePrefix<'code>,
        *mut BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>,
        u32,
    ) -> u32;

/// Uncommon publication callback for a stopped or refused source.
pub(crate) type BorrowedLoopBoundaryHelper =
    for<'runtime, 'code, 'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan> extern "C" fn(
        *const BorrowedLoopRuntimePrefix<'runtime>,
        *const BorrowedLoopCodePrefix<'code>,
        *mut BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>,
        u32,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct BorrowedLoopRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) call_ext: BorrowedLoopCallExtHelper,
    pub(crate) boundary: BorrowedLoopBoundaryHelper,
    pub(crate) code_epoch: &'epoch AtomicU64,
    pub(crate) trace_pattern_generation: &'epoch AtomicU64,
}

impl<'epoch> BorrowedLoopRuntimePrefix<'epoch> {
    pub(crate) fn new(
        code_epoch: &'epoch AtomicU64,
        trace_pattern_generation: &'epoch AtomicU64,
        call_ext: BorrowedLoopCallExtHelper,
        boundary: BorrowedLoopBoundaryHelper,
    ) -> Self {
        Self {
            header: AbiHeader::new(
                AbiKind::RUNTIME_CTX,
                AbiVersion::new(3, 4),
                AbiLayout::of::<BorrowedLoopRuntimePrefix<'_>>(),
            ),
            call_ext,
            boundary,
            code_epoch,
            trace_pattern_generation,
        }
    }
}

#[repr(C)]
pub(crate) struct BorrowedLoopCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) packet: &'plan BorrowedLoopPlan,
    pub(crate) captured_code_epoch: u64,
    pub(crate) captured_trace_pattern_generation: u64,
}

impl<'plan> BorrowedLoopCodePrefix<'plan> {
    pub(crate) fn new(
        packet: &'plan BorrowedLoopPlan,
        captured_code_epoch: u64,
        captured_trace_pattern_generation: u64,
    ) -> Self {
        Self {
            header: AbiHeader::new(
                AbiKind::CODE_CTX,
                AbiVersion::new(3, 4),
                AbiLayout::of::<BorrowedLoopCodePrefix<'_>>(),
            ),
            packet,
            captured_code_epoch,
            captured_trace_pattern_generation,
        }
    }
}

#[repr(C)]
pub(crate) struct BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) lender: &'frame mut NativeBorrowedLoopInvocationScope<
        'scope,
        'loan,
        'dispatch,
        'heap,
        'plan,
        LatencyPolicy,
    >,
    pub(crate) source_ordinal: u32,
    pub(crate) paid_present: u32,
    pub(crate) paid_debit: u32,
    pub(crate) slot_steps_before: u32,
    pub(crate) slot_steps_after: u32,
    pub(crate) fcalls: i32,
    pub(crate) yield_enabled: u32,
    pub(crate) young_pressure: u32,
    pub(crate) logical_frame: u32,
    pub(crate) logical_frame_slots: u32,
    pub(crate) gc_live_present: u32,
    pub(crate) gc_live: u32,
    pub(crate) small_mask: u32,
    pub(crate) small_values: [i64; 18],
    pub(crate) young_cap_words: u64,
    pub(crate) young_count_words: u64,
    pub(crate) base_stack_words: u64,
    pub(crate) physical_stack_words: u64,
}

type ConcreteFrame = BorrowedLoopFramePrefix<'static, 'static, 'static, 'static, 'static, 'static>;

const _: () = {
    assert!(core::mem::size_of::<BorrowedLoopRuntimePrefix<'static>>() == 56);
    assert!(core::mem::align_of::<BorrowedLoopRuntimePrefix<'static>>() == 8);
    assert!(core::mem::size_of::<BorrowedLoopCodePrefix<'static>>() == 48);
    assert!(core::mem::align_of::<BorrowedLoopCodePrefix<'static>>() == 8);
    assert!(core::mem::size_of::<ConcreteFrame>() == 264);
    assert!(core::mem::align_of::<ConcreteFrame>() == 8);
};

impl<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>
    BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>
{
    pub(crate) fn new(
        lender: &'frame mut NativeBorrowedLoopInvocationScope<
            'scope,
            'loan,
            'dispatch,
            'heap,
            'plan,
            LatencyPolicy,
        >,
        receipt: NativeBorrowedLoopEntryReceipt,
    ) -> Result<Self, BorrowedLoopPrefixValueError> {
        let mut frame = Self {
            header: AbiHeader::new(
                AbiKind::NATIVE_FRAME,
                AbiVersion::new(3, 4),
                AbiLayout::of::<BorrowedLoopFramePrefix<'_, '_, '_, '_, '_, '_>>(),
            ),
            lender,
            source_ordinal: 0,
            paid_present: 0,
            paid_debit: 0,
            slot_steps_before: 0,
            slot_steps_after: 0,
            fcalls: 0,
            yield_enabled: 0,
            young_pressure: 0,
            logical_frame: 0,
            logical_frame_slots: 0,
            gc_live_present: 0,
            gc_live: 0,
            small_mask: 0,
            small_values: [0; 18],
            young_cap_words: 0,
            young_count_words: 0,
            base_stack_words: 0,
            physical_stack_words: 0,
        };
        frame.set_entry_receipt(receipt)?;
        Ok(frame)
    }

    pub(crate) fn set_entry_receipt(
        &mut self,
        receipt: NativeBorrowedLoopEntryReceipt,
    ) -> Result<(), BorrowedLoopPrefixValueError> {
        let (frame_kind, frame_slots) = frame_fields(receipt.logical_frame);
        self.source_ordinal = receipt.source_ordinal;
        self.paid_present = u32::from(receipt.paid_debit.is_some());
        self.paid_debit = receipt.paid_debit.unwrap_or(0);
        self.slot_steps_before = receipt.slot_steps;
        self.slot_steps_after = receipt.slot_steps;
        self.fcalls = receipt.fcalls;
        self.yield_enabled = u32::from(receipt.yield_enabled);
        self.young_pressure = u32::from(receipt.capacity.pressure());
        self.logical_frame = frame_kind;
        self.logical_frame_slots = frame_slots;
        self.gc_live_present = u32::from(receipt.gc_live.is_some());
        self.gc_live = u32::from(receipt.gc_live.unwrap_or(0));
        self.small_mask = receipt.small.mask;
        self.small_values = receipt.small.values;
        self.young_cap_words = u64::try_from(receipt.capacity.cap_words())
            .map_err(|_| BorrowedLoopPrefixValueError::WordExtent)?;
        self.young_count_words = u64::try_from(receipt.capacity.count_words())
            .map_err(|_| BorrowedLoopPrefixValueError::WordExtent)?;
        self.base_stack_words = u64::try_from(receipt.base_stack_words)
            .map_err(|_| BorrowedLoopPrefixValueError::WordExtent)?;
        self.physical_stack_words = u64::try_from(receipt.physical_stack_words)
            .map_err(|_| BorrowedLoopPrefixValueError::WordExtent)?;
        Ok(())
    }

    pub(crate) fn set_source_receipt(&mut self, receipt: NativeBorrowedLoopSourceReceipt) {
        let (frame_kind, frame_slots) = frame_fields(receipt.logical_frame);
        self.source_ordinal = receipt.source_ordinal;
        self.paid_present = u32::from(receipt.paid_debit.is_some());
        self.paid_debit = receipt.paid_debit.unwrap_or(0);
        self.slot_steps_before = receipt.slot_steps_before;
        self.slot_steps_after = receipt.slot_steps_after;
        self.fcalls = receipt.fcalls;
        self.logical_frame = frame_kind;
        self.logical_frame_slots = frame_slots;
        self.gc_live_present = u32::from(receipt.gc_live.is_some());
        self.gc_live = u32::from(receipt.gc_live.unwrap_or(0));
        self.small_mask = receipt.small.mask;
        self.small_values = receipt.small.values;
    }
}

fn frame_fields(frame: FrameState) -> (u32, u32) {
    match frame {
        FrameState::NoFrame => (0, 0),
        FrameState::Open { slots } => (1, u32::from(slots)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum BorrowedLoopPrefixValueError {
    #[error("borrowed-loop stack capacity fact exceeds the ABI word range")]
    WordExtent,
}

/// Physical geometry consumed by the entry and body emitters.
pub(crate) struct BorrowedLoopPrefixGeometry {
    pub(crate) runtime: AbiLayout,
    pub(crate) code: AbiLayout,
    pub(crate) frame: AbiLayout,
    pub(crate) call_ext: usize,
    pub(crate) boundary: usize,
    pub(crate) code_epoch: usize,
    pub(crate) trace_pattern_generation: usize,
    pub(crate) packet: usize,
    pub(crate) captured_code_epoch: usize,
    pub(crate) captured_trace_pattern_generation: usize,
    pub(crate) lender: usize,
    pub(crate) source_ordinal: usize,
    pub(crate) paid_present: usize,
    pub(crate) paid_debit: usize,
    pub(crate) slot_steps_before: usize,
    pub(crate) slot_steps_after: usize,
    pub(crate) fcalls: usize,
    pub(crate) yield_enabled: usize,
    pub(crate) young_pressure: usize,
    pub(crate) logical_frame: usize,
    pub(crate) logical_frame_slots: usize,
    pub(crate) gc_live_present: usize,
    pub(crate) gc_live: usize,
    pub(crate) small_mask: usize,
    pub(crate) small_values: usize,
    pub(crate) young_cap_words: usize,
    pub(crate) young_count_words: usize,
    pub(crate) base_stack_words: usize,
    pub(crate) physical_stack_words: usize,
}

pub(crate) fn borrowed_loop_prefix_geometry() -> BorrowedLoopPrefixGeometry {
    BorrowedLoopPrefixGeometry {
        runtime: AbiLayout::of::<BorrowedLoopRuntimePrefix<'static>>(),
        code: AbiLayout::of::<BorrowedLoopCodePrefix<'static>>(),
        frame: AbiLayout::of::<ConcreteFrame>(),
        call_ext: offset_of!(BorrowedLoopRuntimePrefix<'static>, call_ext),
        boundary: offset_of!(BorrowedLoopRuntimePrefix<'static>, boundary),
        code_epoch: offset_of!(BorrowedLoopRuntimePrefix<'static>, code_epoch),
        trace_pattern_generation: offset_of!(
            BorrowedLoopRuntimePrefix<'static>,
            trace_pattern_generation
        ),
        packet: offset_of!(BorrowedLoopCodePrefix<'static>, packet),
        captured_code_epoch: offset_of!(BorrowedLoopCodePrefix<'static>, captured_code_epoch),
        captured_trace_pattern_generation: offset_of!(
            BorrowedLoopCodePrefix<'static>,
            captured_trace_pattern_generation
        ),
        lender: offset_of!(ConcreteFrame, lender),
        source_ordinal: offset_of!(ConcreteFrame, source_ordinal),
        paid_present: offset_of!(ConcreteFrame, paid_present),
        paid_debit: offset_of!(ConcreteFrame, paid_debit),
        slot_steps_before: offset_of!(ConcreteFrame, slot_steps_before),
        slot_steps_after: offset_of!(ConcreteFrame, slot_steps_after),
        fcalls: offset_of!(ConcreteFrame, fcalls),
        yield_enabled: offset_of!(ConcreteFrame, yield_enabled),
        young_pressure: offset_of!(ConcreteFrame, young_pressure),
        logical_frame: offset_of!(ConcreteFrame, logical_frame),
        logical_frame_slots: offset_of!(ConcreteFrame, logical_frame_slots),
        gc_live_present: offset_of!(ConcreteFrame, gc_live_present),
        gc_live: offset_of!(ConcreteFrame, gc_live),
        small_mask: offset_of!(ConcreteFrame, small_mask),
        small_values: offset_of!(ConcreteFrame, small_values),
        young_cap_words: offset_of!(ConcreteFrame, young_cap_words),
        young_count_words: offset_of!(ConcreteFrame, young_count_words),
        base_stack_words: offset_of!(ConcreteFrame, base_stack_words),
        physical_stack_words: offset_of!(ConcreteFrame, physical_stack_words),
    }
}

/// Requirements derived from the exact ABI 3.4 prefixes consumed by emission.
pub(crate) fn borrowed_loop_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements
{
    use dreamvm_native_code::{AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};
    let geometry = borrowed_loop_prefix_geometry();
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 4),
        minimum_layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(AbiKind::RUNTIME_CTX, geometry.runtime),
        requirement(AbiKind::CODE_CTX, geometry.code),
        requirement(AbiKind::NATIVE_FRAME, geometry.frame),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}

/// Commit the concrete prefix geometry and the separate borrowed-loop protocol.
pub(crate) fn borrowed_loop_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"DREAM.borrowed-native-loop.provider-layout.v1\0");
    digest.update(ABI_MAGIC);
    let requirements = borrowed_loop_provider_requirements();
    for requirement in [
        requirements.runtime_ctx(),
        requirements.code_ctx(),
        requirements.native_frame(),
    ] {
        for value in [
            u64::from(requirement.kind.get()),
            u64::from(requirement.minimum_version.major()),
            u64::from(requirement.minimum_version.minor()),
            u64::from(requirement.minimum_layout.size()),
            u64::from(requirement.minimum_layout.align()),
        ] {
            digest.update(value.to_le_bytes());
        }
    }
    let geometry = borrowed_loop_prefix_geometry();
    for offset in [
        AbiHeader::magic_offset(),
        AbiHeader::kind_offset(),
        AbiHeader::version_offset() + AbiVersion::major_offset(),
        AbiHeader::version_offset() + AbiVersion::minor_offset(),
        AbiHeader::layout_offset() + AbiLayout::size_offset(),
        AbiHeader::layout_offset() + AbiLayout::align_offset(),
        geometry.call_ext,
        geometry.boundary,
        geometry.code_epoch,
        geometry.trace_pattern_generation,
        geometry.packet,
        geometry.captured_code_epoch,
        geometry.captured_trace_pattern_generation,
        geometry.lender,
        geometry.source_ordinal,
        geometry.paid_present,
        geometry.paid_debit,
        geometry.slot_steps_before,
        geometry.slot_steps_after,
        geometry.fcalls,
        geometry.yield_enabled,
        geometry.young_pressure,
        geometry.logical_frame,
        geometry.logical_frame_slots,
        geometry.gc_live_present,
        geometry.gc_live,
        geometry.small_mask,
        geometry.small_values,
        geometry.young_cap_words,
        geometry.young_count_words,
        geometry.base_stack_words,
        geometry.physical_stack_words,
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    // SystemV entry/body are (runtime, code, frame) -> status. CallExt adds
    // one source ordinal; the boundary callback also adds an exit mode.
    for value in [3u64, 1, 1, 4, 5, 64, 32, 18] {
        digest.update(value.to_le_bytes());
    }
    for protocol in [
        b"entry:header-check,plan-identity,entry-receipt,body".as_slice(),
        b"body:source-debit,source-step,polls,small-cfg,canonical-effect,retire".as_slice(),
        b"call-ext:exact-source,materialize,canonical-dispatch,refresh-same-owner".as_slice(),
        b"boundary:exact-source,paid-phase,frame,small-roots,gc-live,dispatcher-publication".as_slice(),
        b"capacity:cap-zero-or-saturating-count-plus-base-stack-plus-logical-frame-plus-need-plus-reserved".as_slice(),
        b"small-mask:x0-x15,y0-y1;frame:no-frame=0,open=1".as_slice(),
    ] {
        digest.update((protocol.len() as u64).to_le_bytes());
        digest.update(protocol);
    }
    for exit_code in [
        NativeBorrowedLoopExit::Deopt as u32,
        NativeBorrowedLoopExit::Budget as u32,
        NativeBorrowedLoopExit::Epoch as u32,
        NativeBorrowedLoopExit::AllocationRefused as u32,
        NativeBorrowedLoopExit::TraceChanged as u32,
    ] {
        digest.update(exit_code.to_le_bytes());
    }
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

//! Physical ABI for the scoped transaction entry and its lexical lender.

use core::mem::offset_of;
use core::sync::atomic::{AtomicBool, AtomicU64};

use dreamvm_interp::NativeTransactionInvocationScope;
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::TransactionPlan;

pub(crate) type TransactionOperationHelper =
    for<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'term_scope, 'plan> extern "C" fn(
        *mut TransactionRuntimePrefix<'outer>,
        *const TransactionCodePrefix<'plan>,
        *mut TransactionFramePrefix<
            'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'term_scope, 'plan,
        >,
        u32,
    ) -> u32;

#[repr(C)]
pub(crate) struct TransactionRuntimePrefix<'epoch> {
    pub(crate) header: AbiHeader,
    pub(crate) operation: TransactionOperationHelper,
    pub(crate) code_epoch: &'epoch AtomicU64,
    pub(crate) trace_generation: &'epoch AtomicU64,
    pub(crate) debugger_attached: &'epoch AtomicBool,
    pub(crate) expected_epoch: u64,
    pub(crate) expected_trace_generation: u64,
}

#[repr(C)]
pub(crate) struct TransactionCodePrefix<'plan> {
    pub(crate) header: AbiHeader,
    pub(crate) plan: &'plan TransactionPlan,
}

#[repr(C)]
pub(crate) struct TransactionFramePrefix<
    'outer,
    'services,
    'scope,
    'loan,
    'heap,
    'dispatch,
    'term_scope,
    'plan,
> {
    pub(crate) header: AbiHeader,
    pub(crate) lender: &'outer mut NativeTransactionInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'term_scope,
        'plan,
    >,
    pub(crate) inputs: [i64; 2],
    pub(crate) result: i64,
    pub(crate) source_ordinal: u32,
    pub(crate) prefix_ordinal: u32,
    pub(crate) paid_phase: u32,
    pub(crate) reductions: i32,
    pub(crate) instruction_steps: u32,
    pub(crate) input_mask: u32,
    pub(crate) result_mask: u32,
}

type ConcreteFrame =
    TransactionFramePrefix<'static, 'static, 'static, 'static, 'static, 'static, 'static, 'static>;

pub(crate) fn transaction_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiRequirement, HELPER_CATALOG_VERSION, NativeHelper};
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 5),
        minimum_layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(
            AbiKind::RUNTIME_CTX,
            AbiLayout::of::<TransactionRuntimePrefix<'static>>(),
        ),
        requirement(
            AbiKind::CODE_CTX,
            AbiLayout::of::<TransactionCodePrefix<'static>>(),
        ),
        requirement(AbiKind::NATIVE_FRAME, AbiLayout::of::<ConcreteFrame>()),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}

/// Bind actual field geometry and the four-argument operation protocol.
pub(crate) fn transaction_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"DREAM.scoped-transaction.provider-layout.v1\0");
    digest.update(ABI_MAGIC);
    let requirements = transaction_provider_requirements();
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
    for offset in [
        AbiHeader::magic_offset(),
        AbiHeader::kind_offset(),
        AbiHeader::version_offset() + AbiVersion::major_offset(),
        AbiHeader::version_offset() + AbiVersion::minor_offset(),
        AbiHeader::layout_offset() + AbiLayout::size_offset(),
        AbiHeader::layout_offset() + AbiLayout::align_offset(),
        offset_of!(TransactionRuntimePrefix<'static>, operation),
        offset_of!(TransactionRuntimePrefix<'static>, code_epoch),
        offset_of!(TransactionRuntimePrefix<'static>, trace_generation),
        offset_of!(TransactionRuntimePrefix<'static>, debugger_attached),
        offset_of!(TransactionRuntimePrefix<'static>, expected_epoch),
        offset_of!(TransactionRuntimePrefix<'static>, expected_trace_generation),
        offset_of!(TransactionCodePrefix<'static>, plan),
        offset_of!(ConcreteFrame, lender),
        offset_of!(ConcreteFrame, inputs),
        offset_of!(ConcreteFrame, result),
        offset_of!(ConcreteFrame, source_ordinal),
        offset_of!(ConcreteFrame, prefix_ordinal),
        offset_of!(ConcreteFrame, paid_phase),
        offset_of!(ConcreteFrame, reductions),
        offset_of!(ConcreteFrame, instruction_steps),
        offset_of!(ConcreteFrame, input_mask),
        offset_of!(ConcreteFrame, result_mask),
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    digest.update(b"system-v:entry(ptr,ptr,ptr)->u32;operation(ptr,ptr,ptr,u32)->u32\0");
    digest.update(b"two-i64-inputs;one-i64-result;i32-reductions;u32-steps-and-masks\0");
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

//! Physical interface for a canonical-state native run.
//!
//! The scope and code view are opaque to generated code. Only helper calls may
//! borrow the dispatcher, and each helper restores that loan before returning.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU64};
use dreamvm_native_code::AbiHeader;

/// The source ordinal identifies the published instruction. Further arguments
/// are bounded scalar operands sealed against the bound source by the verifier.
pub(crate) type CanonicalRunHelper0 =
    unsafe extern "C" fn(*mut CanonicalRunPrefix, *const CanonicalCodePrefix, u32) -> u32;
pub(crate) type CanonicalRunHelper1 =
    unsafe extern "C" fn(*mut CanonicalRunPrefix, *const CanonicalCodePrefix, u32, u32) -> u32;
pub(crate) type CanonicalRunHelper2 =
    unsafe extern "C" fn(*mut CanonicalRunPrefix, *const CanonicalCodePrefix, u32, u32, u32) -> u32;
pub(crate) type CanonicalRunHelper3 = unsafe extern "C" fn(
    *mut CanonicalRunPrefix,
    *const CanonicalCodePrefix,
    u32,
    u32,
    u32,
    u32,
) -> u32;
pub(crate) type CanonicalRunHelper4 = unsafe extern "C" fn(
    *mut CanonicalRunPrefix,
    *const CanonicalCodePrefix,
    u32,
    u32,
    u32,
    u32,
    u32,
) -> u32;
pub(crate) type CanonicalRunMaskHelper =
    unsafe extern "C" fn(*mut CanonicalRunPrefix, *const CanonicalCodePrefix, u32, u64) -> u32;

/// Entry and code belong to the same qualified target and are consumed together.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CanonicalTargetView {
    pub(crate) entry: *const u8,
    pub(crate) code: *const CanonicalCodePrefix,
    pub(crate) ordinal: u32,
}

/// Exact semantic operations used by the emitted graph.
#[repr(C)]
pub(crate) struct CanonicalRunHelpers {
    pub(crate) label: CanonicalRunHelper0,
    pub(crate) line: CanonicalRunHelper0,
    pub(crate) tagged_tuple: CanonicalRunHelper4,
    pub(crate) is_eq_exact: CanonicalRunHelper4,
    pub(crate) is_tuple: CanonicalRunHelper2,
    pub(crate) is_nonempty_list: CanonicalRunHelper2,
    pub(crate) is_reference: CanonicalRunHelper2,
    pub(crate) test_arity: CanonicalRunHelper3,
    pub(crate) is_lt: CanonicalRunHelper4,
    pub(crate) select_tuple_arity: CanonicalRunHelper2,
    pub(crate) external_tail_prepare: CanonicalRunHelper2,
    pub(crate) self_bif: CanonicalRunHelper2,
    pub(crate) is_integer: CanonicalRunHelper2,
    pub(crate) is_nil: CanonicalRunHelper2,
    pub(crate) is_ge: CanonicalRunHelper4,
    pub(crate) move_literal: CanonicalRunHelper2,
    pub(crate) loop_rec: CanonicalRunHelper2,
    pub(crate) loop_rec_end: CanonicalRunHelper1,
    pub(crate) remove_message: CanonicalRunHelper0,
    pub(crate) wait: CanonicalRunHelper1,
    pub(crate) send: CanonicalRunHelper0,
    pub(crate) allocate: CanonicalRunHelper2,
    pub(crate) allocate_heap: CanonicalRunHelper3,
    pub(crate) deallocate: CanonicalRunHelper1,
    pub(crate) init_yregs: CanonicalRunMaskHelper,
    pub(crate) move_value: CanonicalRunHelper2,
    pub(crate) swap: CanonicalRunHelper2,
    pub(crate) get_tuple_element: CanonicalRunHelper3,
    pub(crate) get_list: CanonicalRunHelper3,
    pub(crate) put_list: CanonicalRunHelper4,
    pub(crate) select_val: CanonicalRunHelper2,
    pub(crate) try_begin: CanonicalRunHelper2,
    pub(crate) try_end: CanonicalRunHelper1,
    pub(crate) test_heap: CanonicalRunHelper2,
    pub(crate) put_tuple: CanonicalRunHelper2,
    pub(crate) scalar_prepare: CanonicalRunHelper3,
    pub(crate) scalar_publish: CanonicalRunHelper2,
    pub(crate) local_call_prepare: CanonicalRunHelper2,
    pub(crate) local_tail_prepare: CanonicalRunHelper2,
    pub(crate) external_call_prepare: CanonicalRunHelper2,
    pub(crate) fun_call_prepare: CanonicalRunHelper2,
    pub(crate) return_restore: CanonicalRunHelper0,
}

/// Invocation-local exchange. Scalar fields are receipts, never term storage.
#[repr(C)]
pub(crate) struct CanonicalRunPrefix {
    pub(crate) header: AbiHeader,
    pub(crate) scope: *mut c_void,
    pub(crate) active_code: *const CanonicalCodePrefix,
    pub(crate) helpers: CanonicalRunHelpers,
    pub(crate) code_epoch: *const AtomicU64,
    pub(crate) trace_generation: *const AtomicU64,
    pub(crate) debugger_attached: *const AtomicBool,
    pub(crate) expected_epoch: u64,
    pub(crate) expected_trace_generation: u64,
    pub(crate) scalar_inputs: [i64; 2],
    pub(crate) scalar_result: i64,
    pub(crate) predicate: u32,
    pub(crate) source_ordinal: u32,
    pub(crate) source_ip: u32,
    pub(crate) paid_phase: u32,
    pub(crate) reductions: i32,
    pub(crate) instruction_steps: u32,
    pub(crate) preemptible: u32,
    pub(crate) allocation_pressure: u32,
    pub(crate) step_cap: u32,
    pub(crate) target: CanonicalTargetView,
}

/// Immutable exact source, costs and binding view, owned by the invocation.
#[repr(C)]
pub(crate) struct CanonicalCodePrefix {
    pub(crate) header: AbiHeader,
    pub(crate) view: *const c_void,
}

/// Fingerprint the physical provider, signatures, and scalar wire protocol.
pub(crate) fn canonical_run_provider_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use core::mem::{align_of, offset_of, size_of};
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    digest.update(b"DREAM.canonical-run.provider-layout.v1\0");
    digest.update(dreamvm_native_code::ABI_MAGIC);
    for value in [
        AbiHeader::magic_offset(),
        AbiHeader::kind_offset(),
        AbiHeader::version_offset() + dreamvm_native_code::AbiVersion::major_offset(),
        AbiHeader::version_offset() + dreamvm_native_code::AbiVersion::minor_offset(),
        AbiHeader::layout_offset() + dreamvm_native_code::AbiLayout::size_offset(),
        AbiHeader::layout_offset() + dreamvm_native_code::AbiLayout::align_offset(),
        size_of::<CanonicalRunPrefix>(),
        align_of::<CanonicalRunPrefix>(),
        size_of::<CanonicalCodePrefix>(),
        align_of::<CanonicalCodePrefix>(),
        size_of::<CanonicalRunHelpers>(),
        align_of::<CanonicalRunHelpers>(),
        size_of::<CanonicalTargetView>(),
        align_of::<CanonicalTargetView>(),
        offset_of!(CanonicalRunPrefix, header),
        offset_of!(CanonicalRunPrefix, scope),
        offset_of!(CanonicalRunPrefix, active_code),
        offset_of!(CanonicalRunPrefix, helpers),
        offset_of!(CanonicalRunPrefix, code_epoch),
        offset_of!(CanonicalRunPrefix, trace_generation),
        offset_of!(CanonicalRunPrefix, debugger_attached),
        offset_of!(CanonicalRunPrefix, expected_epoch),
        offset_of!(CanonicalRunPrefix, expected_trace_generation),
        offset_of!(CanonicalRunPrefix, scalar_inputs),
        offset_of!(CanonicalRunPrefix, scalar_result),
        offset_of!(CanonicalRunPrefix, predicate),
        offset_of!(CanonicalRunPrefix, source_ordinal),
        offset_of!(CanonicalRunPrefix, source_ip),
        offset_of!(CanonicalRunPrefix, paid_phase),
        offset_of!(CanonicalRunPrefix, reductions),
        offset_of!(CanonicalRunPrefix, instruction_steps),
        offset_of!(CanonicalRunPrefix, preemptible),
        offset_of!(CanonicalRunPrefix, allocation_pressure),
        offset_of!(CanonicalRunPrefix, step_cap),
        offset_of!(CanonicalRunPrefix, target),
        offset_of!(CanonicalCodePrefix, header),
        offset_of!(CanonicalCodePrefix, view),
        offset_of!(CanonicalTargetView, entry),
        offset_of!(CanonicalTargetView, code),
        offset_of!(CanonicalTargetView, ordinal),
        offset_of!(CanonicalRunHelpers, label),
        offset_of!(CanonicalRunHelpers, line),
        offset_of!(CanonicalRunHelpers, tagged_tuple),
        offset_of!(CanonicalRunHelpers, is_eq_exact),
        offset_of!(CanonicalRunHelpers, is_tuple),
        offset_of!(CanonicalRunHelpers, is_nonempty_list),
        offset_of!(CanonicalRunHelpers, is_reference),
        offset_of!(CanonicalRunHelpers, test_arity),
        offset_of!(CanonicalRunHelpers, is_lt),
        offset_of!(CanonicalRunHelpers, select_tuple_arity),
        offset_of!(CanonicalRunHelpers, external_tail_prepare),
        offset_of!(CanonicalRunHelpers, self_bif),
        offset_of!(CanonicalRunHelpers, is_integer),
        offset_of!(CanonicalRunHelpers, is_nil),
        offset_of!(CanonicalRunHelpers, is_ge),
        offset_of!(CanonicalRunHelpers, move_literal),
        offset_of!(CanonicalRunHelpers, loop_rec),
        offset_of!(CanonicalRunHelpers, loop_rec_end),
        offset_of!(CanonicalRunHelpers, remove_message),
        offset_of!(CanonicalRunHelpers, wait),
        offset_of!(CanonicalRunHelpers, send),
        offset_of!(CanonicalRunHelpers, allocate),
        offset_of!(CanonicalRunHelpers, allocate_heap),
        offset_of!(CanonicalRunHelpers, deallocate),
        offset_of!(CanonicalRunHelpers, init_yregs),
        offset_of!(CanonicalRunHelpers, move_value),
        offset_of!(CanonicalRunHelpers, swap),
        offset_of!(CanonicalRunHelpers, get_tuple_element),
        offset_of!(CanonicalRunHelpers, get_list),
        offset_of!(CanonicalRunHelpers, put_list),
        offset_of!(CanonicalRunHelpers, select_val),
        offset_of!(CanonicalRunHelpers, try_begin),
        offset_of!(CanonicalRunHelpers, try_end),
        offset_of!(CanonicalRunHelpers, test_heap),
        offset_of!(CanonicalRunHelpers, put_tuple),
        offset_of!(CanonicalRunHelpers, scalar_prepare),
        offset_of!(CanonicalRunHelpers, scalar_publish),
        offset_of!(CanonicalRunHelpers, local_call_prepare),
        offset_of!(CanonicalRunHelpers, local_tail_prepare),
        offset_of!(CanonicalRunHelpers, external_call_prepare),
        offset_of!(CanonicalRunHelpers, fun_call_prepare),
        offset_of!(CanonicalRunHelpers, return_restore),
    ] {
        digest.update((value as u64).to_le_bytes());
    }
    digest.update(b"abi=3.6;target:entry,code,ordinal;system-v:unsafe-entry(ptr,ptr,u32)->u32;unsafe-helpers(ptr,ptr,u32,operands)->u32\0");
    digest.update(b"label:source-ip;line:source-ip;register:u32-high-y-low-index;init-y-mask:u64;tagged-tuple:reg,arity,tag,fail;is-tuple:src,fail;is-nonempty-list:src,fail;is-reference:src,fail;test-arity:src,arity,fail;is-lt:left,right,kinds,fail;select-tuple-arity:src,table;external-tail:coord,arity;self-bif:coord,dst;is-eq-exact:left,right,kinds,fail;is-integer:src,fail;is-nil:src,fail;is-ge:left,right,kinds,fail;move-literal:coord,dst;loop-rec:dst,fail;loop-rec-end:start;remove-message:none;wait:start;send:none;allocate:slots,live;allocate-heap:slots,words,live;get-list:src,head,tail;put-list:head,tail,dst,kinds;local-tail:label,arity;deallocate:slots;select-val:src,table;move:src,dst;swap:left,right;tuple-read:src,index,dst;try:y,handler;try-end:y;test-heap:words,live;put-tuple:dst,span;scalar-prepare:left,right,input-kind-mask;scalar-publish:dst,live-or-nongc;call:target,arity;return:none\0");
    digest.update(b"continue=0;call-ready=1;return-restored=2;before=3;yield=4;interrupt=5;handoff=6;pending=7;terminal=8;panic=9;tail-ready=10;protocol=4294967295\0");
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

/// Exact physical requirements; the header-only frame slot carries no frame
/// state. Canonical return frames remain process-owned.
pub(crate) fn canonical_run_provider_requirements() -> dreamvm_native_code::ArtifactAbiRequirements
{
    use dreamvm_native_code::{
        AbiKind, AbiLayout, AbiRequirement, AbiVersion, HELPER_CATALOG_VERSION, NativeHelper,
    };
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(3, 6),
        minimum_layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(AbiKind::RUNTIME_CTX, AbiLayout::of::<CanonicalRunPrefix>()),
        requirement(AbiKind::CODE_CTX, AbiLayout::of::<CanonicalCodePrefix>()),
        requirement(AbiKind::NATIVE_FRAME, AbiLayout::of::<AbiHeader>()),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}

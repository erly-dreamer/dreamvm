//! Physical interface for a canonical-state native run.
//!
//! The scope and code view are opaque to generated code. Only helper calls may
//! borrow the dispatcher, and each helper restores that loan before returning.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU64};
use dreamvm_native_code::AbiHeader;

/// One source-bound semantic operation. The source ordinal selects operands
/// from the exact immutable code view; it does not select an operation.
pub(crate) type CanonicalRunHelper = extern "C" fn(
    *mut CanonicalRunPrefix,
    *const CanonicalCodePrefix,
    u32,
) -> u32;

/// Entry and code belong to the same qualified target and are consumed together.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CanonicalTargetView {
    pub(crate) entry: *const u8,
    pub(crate) code: *const CanonicalCodePrefix,
}

/// Exact semantic operations used by the emitted graph.
#[repr(C)]
pub(crate) struct CanonicalRunHelpers {
    pub(crate) tagged_tuple: CanonicalRunHelper,
    pub(crate) allocate: CanonicalRunHelper,
    pub(crate) init_yregs: CanonicalRunHelper,
    pub(crate) move_value: CanonicalRunHelper,
    pub(crate) swap: CanonicalRunHelper,
    pub(crate) get_tuple_element: CanonicalRunHelper,
    pub(crate) try_begin: CanonicalRunHelper,
    pub(crate) try_end: CanonicalRunHelper,
    pub(crate) test_heap: CanonicalRunHelper,
    pub(crate) put_tuple: CanonicalRunHelper,
    pub(crate) scalar_prepare: CanonicalRunHelper,
    pub(crate) scalar_publish: CanonicalRunHelper,
    pub(crate) call_prepare: CanonicalRunHelper,
    pub(crate) return_restore: CanonicalRunHelper,
}

/// Invocation-local exchange. Scalar fields are receipts, never term storage.
#[repr(C)]
pub(crate) struct CanonicalRunPrefix {
    pub(crate) header: AbiHeader,
    pub(crate) scope: *mut c_void,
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
    for value in [
        size_of::<CanonicalRunPrefix>(), align_of::<CanonicalRunPrefix>(),
        size_of::<CanonicalCodePrefix>(), align_of::<CanonicalCodePrefix>(),
        size_of::<CanonicalRunHelpers>(), align_of::<CanonicalRunHelpers>(),
        size_of::<CanonicalTargetView>(), align_of::<CanonicalTargetView>(),
        offset_of!(CanonicalRunPrefix, header), offset_of!(CanonicalRunPrefix, scope),
        offset_of!(CanonicalRunPrefix, helpers), offset_of!(CanonicalRunPrefix, code_epoch),
        offset_of!(CanonicalRunPrefix, trace_generation), offset_of!(CanonicalRunPrefix, debugger_attached),
        offset_of!(CanonicalRunPrefix, expected_epoch), offset_of!(CanonicalRunPrefix, expected_trace_generation),
        offset_of!(CanonicalRunPrefix, scalar_inputs), offset_of!(CanonicalRunPrefix, scalar_result),
        offset_of!(CanonicalRunPrefix, predicate), offset_of!(CanonicalRunPrefix, source_ordinal),
        offset_of!(CanonicalRunPrefix, paid_phase), offset_of!(CanonicalRunPrefix, reductions),
        offset_of!(CanonicalRunPrefix, instruction_steps), offset_of!(CanonicalRunPrefix, preemptible),
        offset_of!(CanonicalRunPrefix, allocation_pressure), offset_of!(CanonicalRunPrefix, step_cap),
        offset_of!(CanonicalRunPrefix, target), offset_of!(CanonicalCodePrefix, header),
        offset_of!(CanonicalCodePrefix, view), offset_of!(CanonicalTargetView, entry),
        offset_of!(CanonicalTargetView, code),
        offset_of!(CanonicalRunHelpers, tagged_tuple), offset_of!(CanonicalRunHelpers, allocate),
        offset_of!(CanonicalRunHelpers, init_yregs), offset_of!(CanonicalRunHelpers, move_value),
        offset_of!(CanonicalRunHelpers, swap), offset_of!(CanonicalRunHelpers, get_tuple_element),
        offset_of!(CanonicalRunHelpers, try_begin), offset_of!(CanonicalRunHelpers, try_end),
        offset_of!(CanonicalRunHelpers, test_heap), offset_of!(CanonicalRunHelpers, put_tuple),
        offset_of!(CanonicalRunHelpers, scalar_prepare), offset_of!(CanonicalRunHelpers, scalar_publish),
        offset_of!(CanonicalRunHelpers, call_prepare), offset_of!(CanonicalRunHelpers, return_restore),
    ] {
        digest.update((value as u64).to_le_bytes());
    }
    digest.update(b"abi=3.6;system-v:entry(ptr,ptr,u32)->u32;helper(ptr,ptr,u32)->u32\0");
    digest.update(b"continue=0;call-ready=1;return-restored=2;before=3;yield=4;interrupt=5;handoff=6;pending=7;terminal=8;panic=9;protocol=4294967295\0");
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

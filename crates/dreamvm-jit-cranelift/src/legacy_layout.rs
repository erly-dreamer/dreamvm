//! Data-only descriptions of the historical owning-term native ABI.
//!
//! Object lowering and artifact inspection use these field positions without
//! constructing runtime frames, resolving helpers, or publishing code bindings.
//! Address-shaped fields describe machine words and carry no pointer authority.

use dreamvm_native_code::{AbiHeader, AbiVersion};

#[repr(C)]
#[allow(dead_code)]
pub(crate) struct LegacyFrameLayout {
    pub(crate) header: AbiHeader,
    pub(crate) bif_table: usize,
    pub(crate) module: usize,
    pub(crate) call_stack: usize,
    pub(crate) unwind: usize,
    pub(crate) process_ctx: usize,
    pub(crate) x_regs: usize,
    pub(crate) y_regs: usize,
    pub(crate) y_len: usize,
    pub(crate) y_cap: usize,
    pub(crate) stack_words: usize,
    pub(crate) fast_stack_limit: usize,
    pub(crate) cont_stack: usize,
    pub(crate) cont_len: usize,
    pub(crate) cont_cap: usize,
    pub(crate) entry_label: usize,
    pub(crate) native_yield_allowed: u32,
    pub(crate) native_resume_label: usize,
    pub(crate) native_resume_cont_id: usize,
    pub(crate) native_resume_x0: i64,
    pub(crate) native_resume_y0: i64,
    pub(crate) native_resume_y_len: usize,
    pub(crate) native_resume_ip: usize,
    pub(crate) process_resume_ip: usize,
    pub(crate) process_step_tag: u32,
    pub(crate) legacy_abi12_reserved_0: u64,
    pub(crate) legacy_abi12_reserved_1: u64,
    pub(crate) append_nil_cache_src: usize,
    pub(crate) append_nil_cache_word: u64,
    pub(crate) append_nil_cache_raw_cost: u32,
    pub(crate) append_nil_cache_valid: u32,
    pub(crate) fcalls: i32,
    pub(crate) status: u32,
    pub(crate) exception_ptr: usize,
}

#[repr(C)]
#[allow(dead_code)]
pub(crate) struct LegacyRuntimeLayout {
    pub(crate) header: AbiHeader,
    pub(crate) epoch_addr: usize,
    pub(crate) helper_version: AbiVersion,
    pub(crate) helper_entries_len: u32,
    pub(crate) helper_entries: usize,
}

#[repr(C)]
#[allow(dead_code)]
pub(crate) struct LegacyCodeLayout {
    pub(crate) header: AbiHeader,
    pub(crate) runtime: usize,
    pub(crate) slots: usize,
    pub(crate) slots_len: usize,
    pub(crate) materials: usize,
    pub(crate) materials_len: usize,
    pub(crate) local_contexts: usize,
    pub(crate) local_contexts_len: usize,
}

#[repr(C)]
#[allow(dead_code)]
struct LegacyTargetLayout {
    entry: usize,
    code_ctx: usize,
}

pub(crate) const CODE_CTX_RUNTIME_OFFSET: i32 =
    std::mem::offset_of!(LegacyCodeLayout, runtime) as i32;
pub(crate) const CODE_CTX_SLOTS_OFFSET: i32 = std::mem::offset_of!(LegacyCodeLayout, slots) as i32;
pub(crate) const CODE_CTX_MATERIALS_OFFSET: i32 =
    std::mem::offset_of!(LegacyCodeLayout, materials) as i32;
pub(crate) const CODE_CTX_LOCAL_CONTEXTS_OFFSET: i32 =
    std::mem::offset_of!(LegacyCodeLayout, local_contexts) as i32;
pub(crate) const RUNTIME_CTX_EPOCH_OFFSET: i32 =
    std::mem::offset_of!(LegacyRuntimeLayout, epoch_addr) as i32;
pub(crate) const RUNTIME_CTX_HELPERS_OFFSET: i32 =
    std::mem::offset_of!(LegacyRuntimeLayout, helper_entries) as i32;
pub(crate) const DISPATCH_SLOT_TARGET_OFFSET: i32 = 0;
pub(crate) const NATIVE_TARGET_ENTRY_OFFSET: i32 =
    std::mem::offset_of!(LegacyTargetLayout, entry) as i32;
pub(crate) const NATIVE_TARGET_CODE_CTX_OFFSET: i32 =
    std::mem::offset_of!(LegacyTargetLayout, code_ctx) as i32;

// This precursor proves the descriptor agrees with the retiring runtime layout.
// The assertion is removed together with that executable owner.
const _: () = {
    assert!(
        std::mem::size_of::<LegacyFrameLayout>() == std::mem::size_of::<crate::frame::JitFrame>()
    );
    assert!(
        std::mem::align_of::<LegacyFrameLayout>() == std::mem::align_of::<crate::frame::JitFrame>()
    );
    assert!(
        std::mem::size_of::<LegacyRuntimeLayout>()
            == std::mem::size_of::<crate::context::JitRuntimeCtx>()
    );
    assert!(
        std::mem::align_of::<LegacyRuntimeLayout>()
            == std::mem::align_of::<crate::context::JitRuntimeCtx>()
    );
    assert!(
        std::mem::size_of::<LegacyCodeLayout>()
            == std::mem::size_of::<crate::context::JitCodeCtx>()
    );
    assert!(
        std::mem::align_of::<LegacyCodeLayout>()
            == std::mem::align_of::<crate::context::JitCodeCtx>()
    );
    assert!(
        std::mem::size_of::<LegacyTargetLayout>()
            == std::mem::size_of::<dreamvm_native_code::NativeTarget>()
    );
    assert!(
        std::mem::align_of::<LegacyTargetLayout>()
            == std::mem::align_of::<dreamvm_native_code::NativeTarget>()
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, header)
            == std::mem::offset_of!(crate::frame::JitFrame, header)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, bif_table)
            == std::mem::offset_of!(crate::frame::JitFrame, bif_table)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, module)
            == std::mem::offset_of!(crate::frame::JitFrame, module)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, call_stack)
            == std::mem::offset_of!(crate::frame::JitFrame, call_stack)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, unwind)
            == std::mem::offset_of!(crate::frame::JitFrame, unwind)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, process_ctx)
            == std::mem::offset_of!(crate::frame::JitFrame, process_ctx)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, x_regs)
            == std::mem::offset_of!(crate::frame::JitFrame, x_regs)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, y_regs)
            == std::mem::offset_of!(crate::frame::JitFrame, y_regs)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, y_len)
            == std::mem::offset_of!(crate::frame::JitFrame, y_len)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, y_cap)
            == std::mem::offset_of!(crate::frame::JitFrame, y_cap)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, stack_words)
            == std::mem::offset_of!(crate::frame::JitFrame, stack_words)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, fast_stack_limit)
            == std::mem::offset_of!(crate::frame::JitFrame, fast_stack_limit)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, cont_stack)
            == std::mem::offset_of!(crate::frame::JitFrame, cont_stack)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, cont_len)
            == std::mem::offset_of!(crate::frame::JitFrame, cont_len)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, cont_cap)
            == std::mem::offset_of!(crate::frame::JitFrame, cont_cap)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, entry_label)
            == std::mem::offset_of!(crate::frame::JitFrame, entry_label)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_yield_allowed)
            == std::mem::offset_of!(crate::frame::JitFrame, native_yield_allowed)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_resume_label)
            == std::mem::offset_of!(crate::frame::JitFrame, native_resume_label)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_resume_cont_id)
            == std::mem::offset_of!(crate::frame::JitFrame, native_resume_cont_id)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_resume_x0)
            == std::mem::offset_of!(crate::frame::JitFrame, native_resume_x0)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_resume_y0)
            == std::mem::offset_of!(crate::frame::JitFrame, native_resume_y0)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_resume_y_len)
            == std::mem::offset_of!(crate::frame::JitFrame, native_resume_y_len)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, native_resume_ip)
            == std::mem::offset_of!(crate::frame::JitFrame, native_resume_ip)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, process_resume_ip)
            == std::mem::offset_of!(crate::frame::JitFrame, process_resume_ip)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, process_step_tag)
            == std::mem::offset_of!(crate::frame::JitFrame, process_step_tag)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, legacy_abi12_reserved_0)
            == std::mem::offset_of!(crate::frame::JitFrame, legacy_abi12_reserved_0)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, legacy_abi12_reserved_1)
            == std::mem::offset_of!(crate::frame::JitFrame, legacy_abi12_reserved_1)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, append_nil_cache_src)
            == std::mem::offset_of!(crate::frame::JitFrame, append_nil_cache_src)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, append_nil_cache_word)
            == std::mem::offset_of!(crate::frame::JitFrame, append_nil_cache_word)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, append_nil_cache_raw_cost)
            == std::mem::offset_of!(crate::frame::JitFrame, append_nil_cache_raw_cost)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, append_nil_cache_valid)
            == std::mem::offset_of!(crate::frame::JitFrame, append_nil_cache_valid)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, fcalls)
            == std::mem::offset_of!(crate::frame::JitFrame, fcalls)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, status)
            == std::mem::offset_of!(crate::frame::JitFrame, status)
    );
    assert!(
        std::mem::offset_of!(LegacyFrameLayout, exception_ptr)
            == std::mem::offset_of!(crate::frame::JitFrame, exception_ptr)
    );
};

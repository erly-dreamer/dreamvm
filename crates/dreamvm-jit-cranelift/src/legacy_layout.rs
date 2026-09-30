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
pub(crate) struct LegacyTargetLayout {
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

/// Status: normal (no error, no deopt).
pub const JITFRAME_OK: u32 = 0;
/// Status: deopt requested (unsupported opcode in function being JIT'd).
pub const JITFRAME_DEOPT: u32 = 1;
/// Status: exception raised.
pub const JITFRAME_EXCEPTION: u32 = 2;
/// Status: return instruction reached at top of call stack.
/// Reserved for intra-module call support.
#[allow(dead_code)]
pub const JITFRAME_RETURN: u32 = 3;
/// Status: the native loop spent its reduction budget and yielded.
///
/// Unlike DEOPT/EXCEPTION (which re-run the whole function from the saved args),
/// a yield is not an error and must not re-run: the loop state is already live in
/// the process's X-register bank (the frame reuses it), and `fcalls` has been
/// written back. The seam re-enters this same call site next slot, resuming the
/// native loop from the updated X registers, mirroring the interpreter's
/// reduction-yield (`InterpError::Yielded`). Only emitted by a self-tail-recursive
/// loop backedge. Not feature-gated: the codegen that emits it
/// (`compile_one`/`emit_instrs`) is always compiled; only execution is gated.
pub const JITFRAME_YIELD: u32 = 4;
/// Status: a native non-tail recursion unwound to the interpreter.
///
/// Unlike DEOPT (re-run the whole leaf from the outermost args, which is both
/// unsound and unfair for recursion), an unwind means each in-flight activation
/// has already spilled its `(resume_ip, live-Y-frame)` into the
/// `JitFrame.unwind` buffer (innermost first, via `shim_spill_frame`), and
/// control has returned all the way to `execute_jit`. The caller reconstructs
/// the interpreter call stack from the buffer and resumes there. Emitted only
/// by a recursion-mode region (`compile_one` self-recursion codegen); never by
/// a leaf. Not feature-gated (the codegen is always compiled; only execution
/// is gated).
pub const JITFRAME_UNWIND: u32 = 5;
/// Status: a recursion-mode region hit a defensive never-taken path (an
/// end-of-function fall-through that a well-formed function reaches only if the
/// static analysis was wrong). The hook handles it by marking the function
/// `interpreter_only` first (breaking any re-entry cycle) and then re-running
/// from the saved args in the interpreter (sound: the region is pure). Distinct
/// from UNWIND so a genuine bail can never be mistaken for an in-flight unwind.
pub const JITFRAME_BAIL: u32 = 6;
/// Status: typed fused recursion suspended as process-owned native state.
pub const JITFRAME_NATIVE_RECURSION_YIELD: u32 = 7;
/// Status: process-aware native region exited to the interpreter.
pub const JITFRAME_PROCESS_EXIT: u32 = 8;

/// Process exit step: continue in the interpreter.
pub const JITFRAME_PROCESS_STEP_CONTINUE: u32 = 0;
/// Process exit step: park on receive.
pub const JITFRAME_PROCESS_STEP_WAIT: u32 = 1;

/// Number of X-register slots in the JIT register file.
pub const X_REG_COUNT: usize = 1024;

/// Historical Y-register scratch geometry used by object inspection.
pub(crate) const LEGACY_Y_STACK_WORDS: usize = 256;
/// Historical continuation scratch geometry used by object inspection.
pub(crate) const LEGACY_CONT_STACK_WORDS: usize = 8192;

/// Portable location described by one historical fused-recursion continuation.
#[derive(Debug, Clone)]
pub(crate) struct LegacyRecursionSite {
    pub(crate) id: usize,
    pub(crate) resume_ip: usize,
    pub(crate) y_len: usize,
}

/// Historical dense helper slot geometry, without a callable address.
#[repr(C)]
#[allow(dead_code)]
pub(crate) struct LegacyHelperBindingLayout {
    ordinal: u32,
    signature: u32,
    address: usize,
}

impl LegacyHelperBindingLayout {
    pub(crate) const ADDRESS_OFFSET: usize = std::mem::offset_of!(Self, address);
}

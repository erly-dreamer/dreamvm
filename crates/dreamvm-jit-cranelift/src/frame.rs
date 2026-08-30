//! `JitFrame`: the per-call register context passed to every JIT'd function.
//!
//! The JIT compiles each BEAM function to a native function with signature:
//! ```text
//! fn jit_fn(frame: *mut JitFrame, code: *const JitCodeCtx) -> u64
//! ```
//! The frame is allocated on the Rust call stack of the outermost JIT entry
//! point and threaded through all intra-module JIT'd calls. It owns the
//! call-scoped service pointers that shims need; immutable generation bindings
//! arrive separately through `JitCodeCtx`. Cross-module calls and
//! deopt-to-interpreter paths construct a temporary interpreter process view
//! from the frame content.
//!
//! ## Layout contract
//!
//! The layout of `JitFrame` is ABI-relevant: the shim functions (in `shims.rs`)
//! receive a `*mut JitFrame` cast from the raw pointer the JIT passes. The
//! `#[repr(C)]` annotation ensures stable field ordering across Rust compiler
//! versions. The common [`dreamvm_native_code::AbiHeader`] is the first field,
//! so the private JIT layout can be checked through the opaque
//! [`dreamvm_native_code::NativeFrame`] boundary before native execution.
//!
//! ## Register file model
//!
//! BEAM uses up to 1024 X-registers and a variable-depth Y-stack. Before native
//! entry, the scheduler hook widens the process-owned X bank to the fixed 1024
//! slots required by current code generation. A reusable thread-local scratch
//! owner supplies the Y stack. Pointers to both homes are stored in the frame
//! so shim functions can access them without additional ABI arguments.

use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, NativeExecutionProduct};
use dreamvm_term::Term;

#[cfg(feature = "unsafe-jit")]
type JitUnwind = Vec<dreamvm_interp::UnwoundFrame>;
#[cfg(not(feature = "unsafe-jit"))]
type JitUnwind = std::ffi::c_void;

/// The register-file context threaded through every JIT'd function call.
///
/// Laid out as `#[repr(C)]` so the shim functions (called via raw function
/// pointers from Cranelift-generated code) can access fields by fixed offsets.
#[repr(C)]
pub struct JitFrame {
    /// Version and concrete-layout description for the opaque native ABI.
    pub header: AbiHeader,
    /// The BIF dispatch table borrowed for this native invocation.
    pub bif_table: *const dreamvm_bif_erlang::BifTable,
    /// The executing module borrowed for this native invocation.
    pub module: *const dreamvm_code_server::ActivatedExecutionModule,
    /// Scratch return-address stack owned by the outer native entry.
    pub call_stack: *mut Vec<usize>,
    /// Recursion-unwind spill buffer owned by the outer native entry.
    pub unwind: *mut JitUnwind,
    /// Optional process-aware BIF context, erased to avoid a lifetime in the ABI.
    pub process_ctx: *mut std::ffi::c_void,
    /// Pointer to the X-register slab (`[Term; X_REG_COUNT]`).
    ///
    /// The caller supplies its process-owned register bank and keeps it valid
    /// for the duration of JIT execution. The widened bank remains with the
    /// process after the native call.
    pub x_regs: *mut Term,
    /// Pointer to the Y-stack backing storage.
    ///
    /// The Y-stack is a `Vec<Term>` whose underlying buffer pointer is stored
    /// here. The `y_len` field tracks the logical length. The shim functions
    /// use `y_regs` + `y_len` + `y_cap` to implement Allocate/Deallocate.
    pub y_regs: *mut Term,
    /// Logical length of the Y-stack (number of currently live Y slots).
    pub y_len: usize,
    /// Allocated capacity of the Y-stack (total slots available).
    pub y_cap: usize,
    /// Logical BEAM-stack words opened by native Allocate instructions.
    ///
    /// This includes each Y slot and one saved-CP word per open frame. It is
    /// separate from `y_len` because typed fused recursion can keep Y values in
    /// SSA while still consuming BEAM-visible stack capacity.
    pub stack_words: usize,
    /// Native stack words available at JIT entry.
    ///
    /// Only the typed fused-recursion path reads this cache. Its admission
    /// whitelist contains no heap-allocating instruction, so the heap occupancy
    /// used to derive the limit cannot become stale while that path runs.
    pub fast_stack_limit: usize,
    /// Pointer to the continuation stack used by fused recursion SCCs.
    pub cont_stack: *mut usize,
    /// Logical length of the continuation stack.
    pub cont_len: usize,
    /// Allocated continuation-stack capacity.
    pub cont_cap: usize,
    /// Entry label selected by a fused-recursion public wrapper.
    pub entry_label: usize,
    /// Whether typed fused recursion may suspend as process-owned native state.
    pub native_yield_allowed: u32,
    /// Label to enter when resuming a typed fused recursion continuation.
    pub native_resume_label: usize,
    /// Continuation id to push before entering `native_resume_label`.
    pub native_resume_cont_id: usize,
    /// Raw fixnum X0 for the pending callee call.
    pub native_resume_x0: i64,
    /// Raw fixnum Y0 payload saved by the pending continuation.
    pub native_resume_y0: i64,
    /// Live Y depth of the current pending-call frame.
    pub native_resume_y_len: usize,
    /// Module-level ip of the current pending-call instruction.
    pub native_resume_ip: usize,
    /// Module-level ip to store on a process-aware native exit.
    pub process_resume_ip: usize,
    /// Process-aware dispatch step tag.
    pub process_step_tag: u32,
    /// First inert word retained at its legacy ABI 1.2 frame offset.
    ///
    /// The deleted timeout-exit shape formerly occupied this word. It is not
    /// runtime state and must remain zero until `LegacyOwningAbi12` is deleted.
    pub(crate) legacy_abi12_reserved_0: u64,
    /// Second inert word retained at its legacy ABI 1.2 frame offset.
    ///
    /// The deleted timeout-exit shape formerly occupied this word. It is not
    /// runtime state and must remain zero until `LegacyOwningAbi12` is deleted.
    pub(crate) legacy_abi12_reserved_1: u64,
    /// Source X register for the nil-RHS append validation cache.
    pub append_nil_cache_src: usize,
    /// Raw `Term` word validated for the nil-RHS append cache.
    pub append_nil_cache_word: u64,
    /// Raw append reduction cost for the cached source term.
    pub append_nil_cache_raw_cost: u32,
    /// Nonzero when the nil-RHS append cache fields are valid.
    pub append_nil_cache_valid: u32,
    /// Reduction counter. Decremented at each JIT call boundary.
    pub fcalls: i32,
    /// Status flag set by shims to signal deopt or exception.
    ///
    /// Zero means "continue". Non-zero codes:
    /// - `JITFRAME_DEOPT`: unsupported opcode encountered; caller must restart
    ///   the function in the interpreter.
    /// - `JITFRAME_EXCEPTION`: an exception was raised; `exception_data` is set.
    pub status: u32,
    /// Opaque exception data when `status == JITFRAME_EXCEPTION`.
    ///
    /// Stores a pointer to a heap-allocated `dreamvm_error::Exception`. The
    /// caller is responsible for dropping it via `exception_drop` shim.
    pub exception_ptr: *mut u8,
}

impl JitFrame {
    /// Header for the current private concrete frame layout.
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    pub fn abi_header() -> AbiHeader {
        AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
            AbiLayout::of::<Self>(),
        )
    }
}

/// Status: normal (no error, no deopt).
pub const JITFRAME_OK: u32 = 0;
/// Status: deopt requested (unsupported opcode in function being JIT'd).
pub const JITFRAME_DEOPT: u32 = 1;
/// Status: exception raised.
#[cfg(feature = "unsafe-jit")]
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
#[cfg(feature = "unsafe-jit")]
pub const JITFRAME_PROCESS_EXIT: u32 = 8;

/// Process exit step: continue in the interpreter.
#[cfg(feature = "unsafe-jit")]
pub const JITFRAME_PROCESS_STEP_CONTINUE: u32 = 0;
/// Process exit step: park on receive.
#[cfg(feature = "unsafe-jit")]
pub const JITFRAME_PROCESS_STEP_WAIT: u32 = 1;

/// Number of X-register slots in the JIT register file.
#[cfg(any(feature = "unsafe-jit", feature = "test-observability"))]
pub const X_REG_COUNT: usize = 1024;

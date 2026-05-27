//! Shim functions called from JIT-compiled code.
//!
//! Each shim receives a `*mut JitFrame` (plus context and arguments) and
//! implements one BEAM-level operation. Shims are registered as symbols in
//! the `JITBuilder` so Cranelift can resolve them at link time.
//!
//! ## Calling convention
//!
//! All shims share the signature:
//! ```text
//! extern "C" fn(frame: *mut JitFrame, ctx: u64, a0: u64, a1: u64, a2: u64) -> u64
//! ```
//!
//! The `ctx` argument is a `*const ShimCtx` cast to `u64`. Shims that need
//! module or BIF table access cast it back.
//!
//! ## Safety
//!
//! - `frame` is always a valid, aligned `*mut JitFrame`.
//! - `frame.x_regs` points to a live `[Term; X_REG_COUNT]` slab.
//! - `frame.y_regs` + `frame.y_len` describe a live `Vec<Term>` slice.
//! - Shims that take `ctx_ptr` as a `u64` cast it to `*const ShimCtx`.
//!   The pointer is valid for the duration of the JIT execution.
//! - Unsafe blocks within shims are minimal and documented.

// All shims use unsafe for raw-pointer access to the JitFrame register file
// and for casting the opaque ctx pointer. The entire module is the unsafe
// execution surface defined by ADR 0009. `unsafe_code = "warn"` is set at
// the crate level; allowing it here avoids -D warnings failures in the
// workspace clippy gate while keeping the warning visible in bare builds.
#![allow(unsafe_code)]

use std::ptr;

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;
use dreamvm_term::{BifRef, Repr, Term};

use crate::frame::{JITFRAME_EXCEPTION, JitFrame, X_REG_COUNT};

// ---------------------------------------------------------------------------
// Context struct threaded alongside the JitFrame.
// ---------------------------------------------------------------------------

/// Context for shim functions that need module or BIF table access.
///
/// Laid out as `#[repr(C)]` for stable field offsets.
#[repr(C)]
pub struct ShimCtx {
    /// The BIF dispatch table.
    pub bif_table: *const BifTable,
    /// The current module.
    pub module: *const DreamModule,
    /// Return-address stack for intra-module calls (not used at Tier 1).
    pub call_stack: *mut Vec<usize>,
}

// ---------------------------------------------------------------------------
// Internal helpers (safe wrappers over raw pointer access)
// ---------------------------------------------------------------------------

/// Read X-register (via direct field pointer arithmetic).
///
/// # Safety
///
/// Same as `read_x`.
unsafe fn x_read(frame: *mut JitFrame, idx: usize) -> Term {
    if idx >= X_REG_COUNT {
        return Term(Repr::Nil);
    }
    let x_ptr = unsafe { (*frame).x_regs };
    // SAFETY: idx < X_REG_COUNT.
    unsafe { x_ptr.add(idx).read() }
}

/// Write `value` to X-register `idx`.
///
/// # Safety
///
/// Same as `read_x`.
unsafe fn x_write(frame: *mut JitFrame, idx: usize, value: Term) {
    if idx >= X_REG_COUNT {
        return;
    }
    let x_ptr = unsafe { (*frame).x_regs };
    // SAFETY: idx < X_REG_COUNT.
    unsafe {
        ptr::write(x_ptr.add(idx), value);
    }
}

/// Read Y-register `idx` (Y(0) = y_stack[y_len - 1]).
///
/// # Safety
///
/// `frame` must be a valid `*mut JitFrame`.
unsafe fn y_read(frame: *mut JitFrame, idx: usize) -> Term {
    let (y_ptr, y_len) = unsafe { ((*frame).y_regs, (*frame).y_len) };
    if idx >= y_len {
        return Term(Repr::Nil);
    }
    let slot = y_len - 1 - idx;
    // SAFETY: slot < y_len; y_ptr points to a valid Vec<Term> buffer.
    unsafe { y_ptr.add(slot).read() }
}

/// Write `value` to Y-register `idx`.
///
/// # Safety
///
/// Same as `y_read`.
unsafe fn y_write(frame: *mut JitFrame, idx: usize, value: Term) {
    let (y_ptr, y_len) = unsafe { ((*frame).y_regs, (*frame).y_len) };
    if idx >= y_len {
        return;
    }
    let slot = y_len - 1 - idx;
    // SAFETY: slot < y_len.
    unsafe {
        ptr::write(y_ptr.add(slot), value);
    }
}

// ---------------------------------------------------------------------------
// LIT_FLAG encoding for comparison shims.
// ---------------------------------------------------------------------------

/// If the high bit of a u64 argument is set, the lower 63 bits are a
/// `*const Term` pointer to a literal value (pinned on the compiler's heap).
/// Otherwise the value is an X-register index.
const LIT_FLAG: u64 = 1u64 << 63;

/// Decode an operand argument: register index or literal pointer.
///
/// # Safety
///
/// If `enc & LIT_FLAG != 0`, `enc & !LIT_FLAG` must be a valid `*const Term`.
unsafe fn decode_operand(frame: *mut JitFrame, enc: u64) -> Term {
    if enc & LIT_FLAG != 0 {
        let ptr = (enc & !LIT_FLAG) as *const Term;
        // SAFETY: caller guarantees ptr is valid.
        unsafe { (*ptr).clone() }
    } else {
        // SAFETY: frame is valid.
        unsafe { x_read(frame, enc as usize) }
    }
}

// ---------------------------------------------------------------------------
// Shim: Move
// ---------------------------------------------------------------------------

/// Move X[src] -> X[dst].
pub extern "C" fn shim_move_x_x(
    frame: *mut JitFrame,
    _ctx: u64,
    src: u64,
    dst: u64,
    _unused: u64,
) -> u64 {
    // SAFETY: frame is a valid JitFrame pointer.
    unsafe {
        let v = x_read(frame, src as usize);
        x_write(frame, dst as usize, v);
    }
    0
}

/// Move literal `*const Term` -> X[dst].
pub extern "C" fn shim_move_lit_x(
    frame: *mut JitFrame,
    _ctx: u64,
    term_ptr: u64,
    dst: u64,
    _unused: u64,
) -> u64 {
    // SAFETY: term_ptr is a valid *const Term (pinned by compiler).
    unsafe {
        let v = (*(term_ptr as *const Term)).clone();
        x_write(frame, dst as usize, v);
    }
    0
}

/// Move X[src] -> Y[dst].
pub extern "C" fn shim_move_x_y(
    frame: *mut JitFrame,
    _ctx: u64,
    src: u64,
    dst: u64,
    _unused: u64,
) -> u64 {
    // SAFETY: frame is valid.
    unsafe {
        let v = x_read(frame, src as usize);
        y_write(frame, dst as usize, v);
    }
    0
}

/// Move Y[src] -> X[dst].
pub extern "C" fn shim_move_y_x(
    frame: *mut JitFrame,
    _ctx: u64,
    src: u64,
    dst: u64,
    _unused: u64,
) -> u64 {
    // SAFETY: frame is valid.
    unsafe {
        let v = y_read(frame, src as usize);
        x_write(frame, dst as usize, v);
    }
    0
}

/// Move literal `*const Term` -> Y[dst].
pub extern "C" fn shim_move_lit_y(
    frame: *mut JitFrame,
    _ctx: u64,
    term_ptr: u64,
    dst: u64,
    _unused: u64,
) -> u64 {
    // SAFETY: term_ptr is valid.
    unsafe {
        let v = (*(term_ptr as *const Term)).clone();
        y_write(frame, dst as usize, v);
    }
    0
}

// ---------------------------------------------------------------------------
// Shim: Allocate / Deallocate
// ---------------------------------------------------------------------------

/// Allocate `n` Y-register slots (push nil into each).
///
/// Returns 0 on success, 1 if insufficient pre-allocated capacity
/// (triggers deopt in the JIT).
pub extern "C" fn shim_allocate(
    frame: *mut JitFrame,
    _ctx: u64,
    n: u64,
    _unused1: u64,
    _unused2: u64,
) -> u64 {
    // SAFETY: frame is valid.
    unsafe {
        let count = n as usize;
        let new_len = (*frame).y_len + count;
        if new_len > (*frame).y_cap {
            return 1; // deopt: caller pre-allocates 256 slots; if exceeded, deopt.
        }
        let y_ptr = (*frame).y_regs;
        for i in (*frame).y_len..new_len {
            ptr::write(y_ptr.add(i), Term(Repr::Nil));
        }
        (*frame).y_len = new_len;
    }
    0
}

/// Deallocate the top `n` Y-register slots.
pub extern "C" fn shim_deallocate(
    frame: *mut JitFrame,
    _ctx: u64,
    n: u64,
    _unused1: u64,
    _unused2: u64,
) -> u64 {
    // SAFETY: frame is valid.
    unsafe {
        let count = n as usize;
        let cur_len = (*frame).y_len;
        let new_len = cur_len.saturating_sub(count);
        let y_ptr = (*frame).y_regs;
        for i in (new_len..cur_len).rev() {
            ptr::drop_in_place(y_ptr.add(i));
            ptr::write(y_ptr.add(i), Term(Repr::Nil));
        }
        (*frame).y_len = new_len;
    }
    0
}

// ---------------------------------------------------------------------------
// Shim: BIF dispatch
// ---------------------------------------------------------------------------

/// Dispatch a 2-argument BIF.
///
/// `bif_raw` = BifRef inner index.
/// `ab_packed` = `(a_idx << 16) | b_idx` (X-register indices).
/// `dst_idx` = destination X-register index.
pub extern "C" fn shim_bif2(
    frame: *mut JitFrame,
    ctx_ptr: u64,
    bif_raw: u64,
    ab_packed: u64,
    dst_idx: u64,
) -> u64 {
    let a_idx = ((ab_packed >> 16) & 0xffff) as usize;
    let b_idx = (ab_packed & 0xffff) as usize;
    let dst = dst_idx as usize;
    let bif_ref = BifRef::new(bif_raw as u32);
    // SAFETY: ctx_ptr is a valid *const ShimCtx for the duration of JIT execution.
    let ctx = unsafe { &*(ctx_ptr as *const ShimCtx) };
    let bif_table = unsafe { &*ctx.bif_table };

    // SAFETY: frame is valid.
    let a = unsafe { x_read(frame, a_idx) };
    let b = unsafe { x_read(frame, b_idx) };

    match bif_table.dispatch(bif_ref, &[a, b]) {
        Ok(result) => {
            // SAFETY: frame is valid.
            unsafe { x_write(frame, dst, result) };
            0
        }
        Err(exc) => {
            let boxed = Box::new(exc);
            let raw = Box::into_raw(boxed) as *mut u8;
            // SAFETY: frame is valid.
            unsafe {
                (*frame).exception_ptr = raw;
                (*frame).status = JITFRAME_EXCEPTION;
            }
            1
        }
    }
}

/// Dispatch a 1-argument BIF.
///
/// `bif_raw` = BifRef inner index.
/// `a_idx` = argument X-register index.
/// `dst_idx` = destination X-register index.
pub extern "C" fn shim_bif1(
    frame: *mut JitFrame,
    ctx_ptr: u64,
    bif_raw: u64,
    a_idx: u64,
    dst_idx: u64,
) -> u64 {
    let dst = dst_idx as usize;
    let bif_ref = BifRef::new(bif_raw as u32);
    // SAFETY: ctx_ptr is valid.
    let ctx = unsafe { &*(ctx_ptr as *const ShimCtx) };
    let bif_table = unsafe { &*ctx.bif_table };

    // SAFETY: frame is valid.
    let a = unsafe { x_read(frame, a_idx as usize) };

    match bif_table.dispatch(bif_ref, &[a]) {
        Ok(result) => {
            // SAFETY: frame is valid.
            unsafe { x_write(frame, dst, result) };
            0
        }
        Err(exc) => {
            let boxed = Box::new(exc);
            let raw = Box::into_raw(boxed) as *mut u8;
            // SAFETY: frame is valid.
            unsafe {
                (*frame).exception_ptr = raw;
                (*frame).status = JITFRAME_EXCEPTION;
            }
            1
        }
    }
}

// ---------------------------------------------------------------------------
// Shim: Comparison
// ---------------------------------------------------------------------------

/// `is_eq_exact`: returns 1 if a == b (=:=), 0 if not.
pub extern "C" fn shim_is_eq_exact(
    frame: *mut JitFrame,
    _ctx: u64,
    a_enc: u64,
    b_enc: u64,
    _unused: u64,
) -> u64 {
    // SAFETY: frame is valid; if LIT_FLAG set, pointer is valid.
    let a = unsafe { decode_operand(frame, a_enc) };
    let b = unsafe { decode_operand(frame, b_enc) };
    if a == b { 1 } else { 0 }
}

/// `is_ge`: returns 1 if a >= b (BEAM term order), 0 if not.
pub extern "C" fn shim_is_ge(
    frame: *mut JitFrame,
    _ctx: u64,
    a_enc: u64,
    b_enc: u64,
    _unused: u64,
) -> u64 {
    let a = unsafe { decode_operand(frame, a_enc) };
    let b = unsafe { decode_operand(frame, b_enc) };
    if a >= b { 1 } else { 0 }
}

/// `is_lt`: returns 1 if a < b, 0 if not.
pub extern "C" fn shim_is_lt(
    frame: *mut JitFrame,
    _ctx: u64,
    a_enc: u64,
    b_enc: u64,
    _unused: u64,
) -> u64 {
    let a = unsafe { decode_operand(frame, a_enc) };
    let b = unsafe { decode_operand(frame, b_enc) };
    if a < b { 1 } else { 0 }
}

/// `is_integer`: returns 1 if src is an integer (Int or BigInt), 0 if not.
pub extern "C" fn shim_is_integer(
    frame: *mut JitFrame,
    _ctx: u64,
    src_enc: u64,
    _unused1: u64,
    _unused2: u64,
) -> u64 {
    let v = unsafe { decode_operand(frame, src_enc) };
    if matches!(v.0, Repr::Int(_) | Repr::BigInt(_)) {
        1
    } else {
        0
    }
}

/// `is_atom`: returns 1 if src is an atom, 0 if not.
pub extern "C" fn shim_is_atom(
    frame: *mut JitFrame,
    _ctx: u64,
    src_enc: u64,
    _unused1: u64,
    _unused2: u64,
) -> u64 {
    let v = unsafe { decode_operand(frame, src_enc) };
    if matches!(v.0, Repr::Atom(_)) { 1 } else { 0 }
}

// ---------------------------------------------------------------------------
// Shim: SelectVal
// ---------------------------------------------------------------------------

/// Multi-way branch. Returns the target label number.
///
/// `src_enc` = source operand (X-reg index or LIT_FLAG|ptr).
/// `cases_ptr` = pointer to `&[(Term, u32)]` data (packed slice).
/// `packed` = `(cases_len << 32) | fail_label_number`.
pub extern "C" fn shim_select_val(
    frame: *mut JitFrame,
    _ctx: u64,
    src_enc: u64,
    cases_ptr: u64,
    packed: u64,
) -> u64 {
    let cases_len = (packed >> 32) as usize;
    let fail_label = packed & 0xffff_ffff;
    // SAFETY: decode_operand is safe under the frame invariant.
    let v = unsafe { decode_operand(frame, src_enc) };
    if cases_ptr == 0 || cases_len == 0 {
        return fail_label;
    }
    // SAFETY: cases_ptr was produced by `state.pin_cases` which keeps the
    // Vec alive in `CompiledFunction._pinned_cases`. The slice is valid.
    let cases: &[(Term, u32)] =
        unsafe { std::slice::from_raw_parts(cases_ptr as *const (Term, u32), cases_len) };
    for (case_val, label) in cases {
        if *case_val == v {
            return *label as u64;
        }
    }
    fail_label
}

// ---------------------------------------------------------------------------
// Exception helpers
// ---------------------------------------------------------------------------

/// Take the `Exception` stored in `frame.exception_ptr`, returning ownership.
///
/// Returns `None` if the pointer is null.
///
/// # Safety
///
/// `frame` must be valid. `exception_ptr` must be either null or a valid
/// pointer produced by `Box::into_raw(Box::new(Exception))`.
#[cfg(feature = "unsafe-jit")]
pub unsafe fn take_frame_exception(frame: *mut JitFrame) -> Option<dreamvm_error::Exception> {
    // SAFETY: frame is valid.
    let raw = unsafe { (*frame).exception_ptr };
    if raw.is_null() {
        None
    } else {
        // SAFETY: raw was produced by Box::into_raw(Box::new(Exception)).
        let exc = unsafe { *Box::from_raw(raw as *mut dreamvm_error::Exception) };
        // SAFETY: frame is valid.
        unsafe {
            (*frame).exception_ptr = ptr::null_mut();
        }
        Some(exc)
    }
}

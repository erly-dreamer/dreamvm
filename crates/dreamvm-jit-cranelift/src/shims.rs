//! Shim functions called from JIT-compiled code.
//!
//! Each shim receives a `*mut JitFrame` (plus context and arguments) and
//! implements one BEAM-level operation. Generated code reaches the selected
//! implementations through the validated runtime-helper table.
//!
//! ## Feature gating
//!
//! The real shim implementations use `unsafe` raw-pointer access to `JitFrame`
//! fields and are only compiled when the `unsafe-jit` feature is enabled. The
//! default build compiles safe no-op stubs with the same signatures: they are
//! addressable for JIT symbol registration but will never be called at runtime
//! (execution is also gated on `unsafe-jit`). This keeps
//! `#![forbid(unsafe_code)]` intact in the default build.
//!
//! ## Calling convention
//!
//! All shims share the signature:
//! ```text
//! extern "C" fn(frame: *mut JitFrame, ctx: u64, a0: u64, a1: u64, a2: u64) -> u64
//! ```
//!
//! The `ctx` argument is the entry's immutable `*const JitCodeCtx` cast to
//! `u64`. Call-scoped module, BIF, unwind, and process services live in
//! `JitFrame`; shims that need them read the frame instead of the reusable code
//! binding.

// ---------------------------------------------------------------------------
// Unsafe implementation (only compiled with the `unsafe-jit` feature)
// ---------------------------------------------------------------------------

#[cfg(feature = "unsafe-jit")]
mod shims_impl {
    //! Real shim implementations. This module is the only place in
    //! `dreamvm-jit-cranelift` that contains unsafe code. All unsafe blocks are
    //! minimal and documented. The module is the blast-radius boundary required
    //! by ADR 0009 section 4.

    #![allow(unsafe_code)]

    use std::{ptr, sync::OnceLock};

    use dreamvm_error::NativeOutcome;
    #[cfg(feature = "test-observability")]
    use dreamvm_interp::map_update_observation::{
        MapUpdateBackend, MapUpdateOperation, MapUpdateSource, begin_map_update_observation,
    };
    use dreamvm_ir::{BsMatchCommand, Register};
    use dreamvm_term::{
        BifRef, BinaryMatchContext, OffHeapTerm, ReprView, Term,
        fixnum::{FIXNUM_MAX, FIXNUM_MIN, HEAP_TAG_MAX, SMALL_TAG, TAG_MASK, TAG_SHIFT},
    };
    use smallvec::SmallVec;

    use crate::frame::{
        JITFRAME_DEOPT, JITFRAME_EXCEPTION, JITFRAME_PROCESS_EXIT, JITFRAME_PROCESS_STEP_CONTINUE,
        JITFRAME_PROCESS_STEP_WAIT, JITFRAME_UNWIND, JitFrame, X_REG_COUNT,
    };

    // -----------------------------------------------------------------------
    // Internal helpers (safe wrappers over raw pointer access)
    // -----------------------------------------------------------------------

    /// Read (clone) X-register `idx` from the frame.
    ///
    /// Registers hold owned `Term`s for the duration of the JIT call. A read
    /// returns a *clone*, matching the interpreter's clone-on-read model
    /// (`reg.clone()`): the register slot keeps its value. `Term` owns heap
    /// data (bignums, conses, tuples, binaries, funs, resources) and has a real
    /// `Drop`, so a bitwise `ptr::read` would duplicate ownership and
    /// double-free when both the slot and the returned copy are later dropped.
    ///
    /// # Safety
    ///
    /// `frame` must be a valid `*mut JitFrame`. `x_regs` must point to a live
    /// `[Term; X_REG_COUNT]` slab for the duration of the JIT call.
    unsafe fn x_read(frame: *mut JitFrame, idx: usize) -> Term {
        if idx >= X_REG_COUNT {
            return Term::nil();
        }
        let x_ptr = unsafe { (*frame).x_regs };
        // SAFETY: idx < X_REG_COUNT; the slot holds an initialized Term.
        unsafe { (*x_ptr.add(idx)).clone() }
    }

    /// Read (clone) Y-register `idx` from the current frame.
    ///
    /// Y registers are addressed top-relative, matching interpreter indexing.
    ///
    /// # Safety
    ///
    /// Same as `x_read`, and `y_regs` must point at live slots through `y_len`.
    unsafe fn y_read(frame: *mut JitFrame, idx: usize) -> Term {
        let y_len = unsafe { (*frame).y_len };
        if idx >= y_len {
            return Term::nil();
        }
        let y_ptr = unsafe { (*frame).y_regs.add(y_len - 1 - idx) };
        // SAFETY: idx < y_len; the slot holds an initialized Term.
        unsafe { (*y_ptr).clone() }
    }

    /// Write `value` to X-register `idx`, dropping the previous occupant.
    ///
    /// The slot already holds an initialized `Term`; assigning through the
    /// dereferenced pointer runs the old value's destructor before storing the
    /// new one (a `ptr::write` would leak the previous occupant instead).
    ///
    /// # Safety
    ///
    /// Same as `x_read`.
    unsafe fn x_write(frame: *mut JitFrame, idx: usize, value: Term) {
        if idx >= X_REG_COUNT {
            return;
        }
        let x_ptr = unsafe { (*frame).x_regs };
        // SAFETY: idx < X_REG_COUNT; the slot holds an initialized Term, so
        // assignment drops the old value rather than overwriting blindly.
        unsafe {
            *x_ptr.add(idx) = value;
        }
    }

    /// Write `value` to Y-register `idx`, dropping the previous occupant.
    ///
    /// The Y drop-safe counterpart of [`x_write`]: `get_list`/`put_list` in
    /// recursion mode may target a live Y slot (the saved-head cons pattern,
    /// e.g. sieve's `get_list {x,0},{y,0},{x,0}`). Y registers are addressed
    /// top-relative, matching [`y_read`] / the interpreter.
    ///
    /// # Safety
    ///
    /// `frame` must be valid and `y_regs` must point at initialized `Term`
    /// slots through `y_len`.
    unsafe fn y_write(frame: *mut JitFrame, idx: usize, value: Term) {
        let y_len = unsafe { (*frame).y_len };
        if idx >= y_len {
            return;
        }
        let y_ptr = unsafe { (*frame).y_regs.add(y_len - 1 - idx) };
        // SAFETY: idx < y_len; the slot holds an initialized Term, so assignment
        // drops the old value rather than overwriting blindly.
        unsafe {
            *y_ptr = value;
        }
    }

    /// Read a `Term`'s tagged word without changing ownership.
    ///
    /// `Term` is `#[repr(transparent)]` over `u64`. This does not duplicate a
    /// heap term because it only copies the representation word for comparison.
    #[inline]
    unsafe fn term_raw_word(term: &Term) -> u64 {
        // SAFETY: `Term` is repr(transparent) over u64.
        unsafe { ptr::read((term as *const Term).cast::<u64>()) }
    }

    /// Write an integer result to X, eliding the generic `Term::drop` path when
    /// both the old and new values are fixnums.
    ///
    /// `Term` is `#[repr(transparent)]` over the tagged word, and the JIT
    /// already relies on that contract for native fixnum loads. This helper uses
    /// the same contract only in the no-ownership case: a fixnum slot owns no
    /// heap payload, and an in-range integer result encodes as a fixnum. If the
    /// old slot is not a fixnum, or the result must promote to bignum, we fall
    /// back to `x_write` so the previous occupant is dropped correctly.
    ///
    /// # Safety
    ///
    /// Same as `x_write`.
    unsafe fn x_write_int(frame: *mut JitFrame, idx: usize, result: i64) {
        if idx >= X_REG_COUNT {
            return;
        }

        if !(FIXNUM_MIN..=FIXNUM_MAX).contains(&result) {
            // SAFETY: frame is valid by the caller contract.
            unsafe { x_write(frame, idx, Term::int(result)) };
            return;
        }

        let x_ptr = unsafe { (*frame).x_regs.add(idx) };
        let word_ptr = x_ptr.cast::<u64>();
        // SAFETY: `Term` is repr(transparent) over u64; idx was bounds-checked.
        let old_word = unsafe { ptr::read(word_ptr) };
        if old_word & TAG_MASK == SMALL_TAG {
            let new_word = ((result as u64) << TAG_SHIFT) | SMALL_TAG;
            // SAFETY: old and new are fixnum immediates, so no destructor is
            // required for the overwritten occupant.
            unsafe { ptr::write(word_ptr, new_word) };
        } else {
            // SAFETY: frame is valid by the caller contract.
            unsafe { x_write(frame, idx, Term::int(result)) };
        }
    }

    /// Write an integer result to Y, eliding drops when both values are
    /// immediates.
    ///
    /// # Safety
    ///
    /// `frame` must be valid and `y_regs` must point at initialized `Term`
    /// slots through `y_len`.
    unsafe fn y_write_int(frame: *mut JitFrame, idx: usize, result: i64) {
        let y_len = unsafe { (*frame).y_len };
        if idx >= y_len {
            return;
        }

        let y_ptr = unsafe { (*frame).y_regs.add(y_len - 1 - idx) };
        if !(FIXNUM_MIN..=FIXNUM_MAX).contains(&result) {
            // SAFETY: frame and slot are valid by the caller contract.
            unsafe {
                *y_ptr = Term::int(result);
            }
            return;
        }

        let word_ptr = y_ptr.cast::<u64>();
        // SAFETY: `Term` is repr(transparent) over u64; idx was bounds-checked.
        let old_word = unsafe { ptr::read(word_ptr) };
        if old_word & TAG_MASK == SMALL_TAG {
            let new_word = ((result as u64) << TAG_SHIFT) | SMALL_TAG;
            // SAFETY: old and new are fixnum immediates, so no destructor is
            // required for the overwritten occupant.
            unsafe { ptr::write(word_ptr, new_word) };
        } else {
            // SAFETY: frame and slot are valid by the caller contract.
            unsafe {
                *y_ptr = Term::int(result);
            }
        }
    }

    /// Move the current Y frame into the unwind buffer.
    ///
    /// # Safety
    ///
    /// `frame` must be valid for the duration of the JIT call.
    unsafe fn spill_frame_to_unwind(frame: *mut JitFrame, resume_ip: usize, len: usize) {
        // SAFETY: frame is valid; y_regs points at a live Vec<Term> buffer.
        let (y_ptr, y_len) = unsafe { ((*frame).y_regs, (*frame).y_len) };
        let base = y_len.saturating_sub(len);
        let mut y_frame: Vec<Term> = Vec::with_capacity(len);
        for i in base..y_len {
            // SAFETY: i < y_len <= y_cap; the slot holds an initialized Term.
            unsafe {
                let t = ptr::read(y_ptr.add(i));
                ptr::write(y_ptr.add(i), Term::nil());
                y_frame.push(t);
            }
        }
        // SAFETY: frame is valid.
        unsafe {
            (*frame).y_len = base;
            (*frame).stack_words = (*frame).stack_words.saturating_sub(len.saturating_add(1));
        }
        // SAFETY: frame.unwind points at the execute_jit-owned Vec, valid for the
        // duration of the call.
        let unwind = unsafe { &mut *(*frame).unwind };
        unwind.push(dreamvm_interp::UnwoundFrame { resume_ip, y_frame });
    }

    #[inline]
    fn is_immediate_word(word: u64) -> bool {
        word & TAG_MASK > HEAP_TAG_MAX
    }

    // -----------------------------------------------------------------------
    // LIT_FLAG encoding for comparison shims
    // -----------------------------------------------------------------------

    /// If the high bit of a u64 argument is set, the lower 63 bits are a
    /// `*const Term` pointer to a literal value (pinned on the compiler's heap).
    /// Otherwise the value is an X-register index.
    const LIT_FLAG: u64 = 1u64 << 63;
    const Y_REG_FLAG: u64 = 1u64 << 62;

    /// `get_list` packs its two destinations as `(hd << 32) | tl`, each in a
    /// 32-bit field. The top bit of a field marks a Y-register destination
    /// (else X); the low 31 bits are the register index (register indices are
    /// far below 2^31). Kept in sync with the compiler-side constant of the
    /// same name. Recursion mode uses this for the saved-head cons pattern
    /// (e.g. sieve's `get_list {x,0},{y,0},{x,0}`); the leaf path only ever
    /// encodes X destinations, so the flag stays clear there.
    const GETLIST_DST_Y_FLAG: u32 = 1u32 << 31;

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
        } else if enc & Y_REG_FLAG != 0 {
            // SAFETY: frame is valid.
            unsafe { y_read(frame, (enc & !Y_REG_FLAG) as usize) }
        } else {
            // SAFETY: frame is valid.
            unsafe { x_read(frame, enc as usize) }
        }
    }

    // -----------------------------------------------------------------------
    // Shim: Move
    // -----------------------------------------------------------------------

    /// Store an integer arithmetic result into `X[dst]`, drop-safe.
    ///
    /// The Tier-2 fixnum fast path (`GcBif2`/`Bif2` for `erlang:+`/`erlang:-`
    /// with both operands runtime fixnums) computes the result natively --
    /// `iadd`/`isub` over the two i61 values extracted from the tagged words --
    /// and calls this shim to box and store it, replacing the generic
    /// `shim_bif2` dispatch. Two i61 values cannot overflow `i64`, so `result`
    /// is the exact sum/difference; [`Term::int`] boxes it as a fixnum when it
    /// lands back in i61 range or a bignum otherwise. That is byte-identical to
    /// `IntFastOp::eval`'s `Add`/`Sub` arm, which returns `Term::from(i64)` on
    /// the non-overflow path and `Term::from` == `Term::int`. The store drops
    /// the previous X occupant (a bare `ptr::write` would leak a boxed one).
    pub extern "C" fn shim_store_int(
        frame: *mut JitFrame,
        _ctx: u64,
        result: u64,
        dst: u64,
        _unused: u64,
    ) -> u64 {
        // SAFETY: frame is a valid JitFrame pointer.
        unsafe { x_write_int(frame, dst as usize, result as i64) };
        0
    }

    /// Store a boolean comparison result into `X[dst]`, drop-safe.
    pub extern "C" fn shim_store_bool(
        frame: *mut JitFrame,
        _ctx: u64,
        result: u64,
        dst: u64,
        _unused: u64,
    ) -> u64 {
        static TRUE_TERM: OnceLock<OffHeapTerm> = OnceLock::new();
        static FALSE_TERM: OnceLock<OffHeapTerm> = OnceLock::new();

        // Atoms are immediate words. Cache detached values once to avoid a
        // registry lookup on every comparison; cloning them is a word copy and
        // is safe on every scheduler thread.
        let term = if result != 0 {
            TRUE_TERM
                .get_or_init(|| {
                    OffHeapTerm::detach(&Term::atom("true".parse().expect("valid boolean atom")))
                })
                .as_term()
                .clone()
        } else {
            FALSE_TERM
                .get_or_init(|| {
                    OffHeapTerm::detach(&Term::atom("false".parse().expect("valid boolean atom")))
                })
                .as_term()
                .clone()
        };
        // SAFETY: frame is a valid JitFrame pointer.
        unsafe { x_write(frame, dst as usize, term) };
        0
    }

    /// Move X[src] -> X[dst].
    pub extern "C" fn shim_move_x_x(
        frame: *mut JitFrame,
        _ctx: u64,
        src: u64,
        dst: u64,
        _unused: u64,
    ) -> u64 {
        // SAFETY: frame is valid.
        unsafe {
            let src = src as usize;
            if src >= X_REG_COUNT {
                return 0;
            }
            let dst = dst as usize;
            if dst >= X_REG_COUNT || src == dst {
                return 0;
            }

            let src_slot = (*frame).x_regs.add(src);
            let dst_slot = (*frame).x_regs.add(dst);
            let src_word = ptr::read(src_slot.cast::<u64>());
            let old_word = ptr::read(dst_slot.cast::<u64>());

            if is_immediate_word(src_word) && is_immediate_word(old_word) {
                ptr::write(dst_slot.cast::<u64>(), src_word);
            } else {
                *dst_slot = (*src_slot).clone();
            }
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
            let dst = dst as usize;
            if dst >= X_REG_COUNT {
                return 0;
            }

            let src_slot = term_ptr as *const Term;
            let dst_slot = (*frame).x_regs.add(dst);
            let src_word = ptr::read(src_slot.cast::<u64>());
            let old_word = ptr::read(dst_slot.cast::<u64>());

            if is_immediate_word(src_word) && is_immediate_word(old_word) {
                ptr::write(dst_slot.cast::<u64>(), src_word);
            } else {
                *dst_slot = (*src_slot).clone();
            }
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
            let src = src as usize;
            if src >= X_REG_COUNT {
                return 0;
            }
            let dst = dst as usize;
            let y_len = (*frame).y_len;
            if dst >= y_len {
                return 0;
            }

            let x_slot = (*frame).x_regs.add(src);
            let y_slot = (*frame).y_regs.add(y_len - 1 - dst);
            let x_word = x_slot.cast::<u64>();
            let y_word = y_slot.cast::<u64>();
            let src_word = ptr::read(x_word);
            let old_word = ptr::read(y_word);

            if is_immediate_word(src_word) && is_immediate_word(old_word) {
                ptr::write(y_word, src_word);
            } else {
                *y_slot = (*x_slot).clone();
            }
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
            let src = src as usize;
            let y_len = (*frame).y_len;
            if src >= y_len {
                return 0;
            }
            let dst = dst as usize;
            if dst >= X_REG_COUNT {
                return 0;
            }

            let src_slot = (*frame).y_regs.add(y_len - 1 - src);
            let dst_slot = (*frame).x_regs.add(dst);
            let src_word = ptr::read(src_slot.cast::<u64>());
            let old_word = ptr::read(dst_slot.cast::<u64>());

            if is_immediate_word(src_word) && is_immediate_word(old_word) {
                ptr::write(dst_slot.cast::<u64>(), src_word);
            } else {
                *dst_slot = (*src_slot).clone();
            }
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
            let dst = dst as usize;
            let y_len = (*frame).y_len;
            if dst >= y_len {
                return 0;
            }

            let src_slot = term_ptr as *const Term;
            let dst_slot = (*frame).y_regs.add(y_len - 1 - dst);
            let src_word = ptr::read(src_slot.cast::<u64>());
            let old_word = ptr::read(dst_slot.cast::<u64>());

            if is_immediate_word(src_word) && is_immediate_word(old_word) {
                ptr::write(dst_slot.cast::<u64>(), src_word);
            } else {
                *dst_slot = (*src_slot).clone();
            }
        }
        0
    }

    // -----------------------------------------------------------------------
    // Shim: Allocate / Deallocate
    // -----------------------------------------------------------------------

    /// Check one BEAM heap reservation against the running process arena.
    ///
    /// Returns 0 when the words fit and 1 when the native region must deopt so
    /// the scheduler can collect and resize at the instruction boundary.
    pub extern "C" fn shim_heap_need(
        frame: *mut JitFrame,
        _ctx: u64,
        words: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        // SAFETY: generated shim calls always pass their live `JitFrame`.
        let native_stack_words = unsafe { (*frame).stack_words };
        u64::from(!dreamvm_gc::request_young_capacity(
            (words as usize).saturating_add(native_stack_words),
        ))
    }

    /// Allocate `n` Y-register slots.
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
            // The scratch stack invariant keeps every slot beyond y_len nil.
            // Deallocate and spill restore nil before shrinking the live range,
            // and execute_jit cleans any remaining live slots before recycling
            // the buffer. Allocation can therefore expose those initialized nil
            // slots by bumping y_len without writing them again.
            (*frame).y_len = new_len;
            (*frame).stack_words = (*frame).stack_words.saturating_add(count.saturating_add(1));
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
                let slot = y_ptr.add(i);
                let word = ptr::read(slot.cast::<u64>());
                if !is_immediate_word(word) {
                    ptr::drop_in_place(slot);
                }
                ptr::write(y_ptr.add(i), Term::nil());
            }
            (*frame).y_len = new_len;
            (*frame).stack_words = (*frame).stack_words.saturating_sub(count.saturating_add(1));
        }
        0
    }

    // -----------------------------------------------------------------------
    // Shim: recursion unwind spill (Shape-1)
    // -----------------------------------------------------------------------

    /// Spill the CURRENT activation's live Y frame to the unwind buffer, moving
    /// the top `len` Y slots out (no clone, no drop) and pushing an
    /// [`dreamvm_interp::UnwoundFrame`] `{resume_ip, y_frame}` onto
    /// `ctx.unwind`. Then decrement `y_len` by `len` so the caller's frame
    /// becomes the new top. Returns 0.
    ///
    /// Emitted by a recursion-mode region at every native unwind site: a
    /// budget-spent self-call (`resume_ip` = the call ip), a callee that itself
    /// unwound (`resume_ip` = call ip + 1), or a specialisation-miss / raise
    /// (`resume_ip` = the faulting op). `len` is a compile-time constant (the
    /// statically-verified Y depth at `resume_ip`). Frames accumulate INNERMOST
    /// first, which is exactly the order the native stack unwinds (the deepest
    /// activation spills before returning to its caller).
    ///
    /// The MOVE (not clone) is essential: the term leaves the native Y-stack and
    /// its ownership transfers into the buffer, so `execute_jit`'s buffer-cleanup
    /// (which nils `[0..y_len]`) does not double-free it, and the interpreter
    /// owns it after reconstruction.
    pub extern "C" fn shim_spill_frame(
        frame: *mut JitFrame,
        _code_ctx: u64,
        resume_ip: u64,
        len: u64,
        _unused: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        unsafe { spill_frame_to_unwind(frame, resume_ip as usize, len as usize) };
        0
    }

    /// Cold typed-recursion unwind helper.
    ///
    /// `packed` stores `(resume_ip << 32) | y_len`. The caller stores the live
    /// `fcalls` and continuation length before calling this shim. This helper
    /// materializes raw X0/Y0 payloads into the normal frame and spills the
    /// current activation, leaving continuation draining to generated code.
    pub extern "C" fn shim_typed_current_spill(
        frame: *mut JitFrame,
        _code_ctx: u64,
        x0: u64,
        y0: u64,
        packed: u64,
    ) -> u64 {
        let resume_ip = (packed >> 32) as usize;
        let y_len = (packed & 0xffff_ffff) as usize;
        // SAFETY: frame is valid by the shim ABI.
        unsafe {
            x_write_int(frame, 0, x0 as i64);
            (*frame).y_len = y_len;
            if y_len > 0 {
                y_write_int(frame, 0, y0 as i64);
            }
            spill_frame_to_unwind(frame, resume_ip, y_len);
        }
        0
    }

    /// Cold fused-tail unwind helper for the arity-1/2 raw tail-cycle shapes.
    ///
    /// `packed` stores `(resume_ip << 32) | arity`. Tail-cycle unwind frames
    /// have an empty Y frame, so this helper materializes the raw X args, spills
    /// the frame-less continuation, and returns `JITFRAME_UNWIND` directly.
    pub extern "C" fn shim_raw_tail_unwind(
        frame: *mut JitFrame,
        _code_ctx: u64,
        raw0: u64,
        raw1: u64,
        packed: u64,
    ) -> u64 {
        let resume_ip = (packed >> 32) as usize;
        let arity = (packed & 0xffff_ffff) as usize;
        // SAFETY: frame is valid by the shim ABI.
        unsafe {
            if arity > 0 {
                x_write_int(frame, 0, raw0 as i64);
            }
            if arity > 1 {
                x_write_int(frame, 1, raw1 as i64);
            }
            spill_frame_to_unwind(frame, resume_ip, 0);
        }
        u64::from(JITFRAME_UNWIND)
    }

    unsafe fn spill_process_exit(frame: *mut JitFrame, packed: u64, step_tag: u32) {
        let resume_ip = (packed >> 32) as usize;
        let y_len = (packed & 0xffff_ffff) as usize;
        // SAFETY: frame is valid by the shim ABI.
        unsafe {
            (*frame).process_resume_ip = resume_ip;
            (*frame).process_step_tag = step_tag;
            spill_frame_to_unwind(frame, resume_ip, y_len);
        }
    }

    /// Spill the current activation and resume in the interpreter.
    ///
    /// `packed` stores `(resume_ip << 32) | y_len`.
    pub extern "C" fn shim_process_exit_continue(
        frame: *mut JitFrame,
        _code_ctx: u64,
        packed: u64,
        _unused0: u64,
        _unused1: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        unsafe {
            spill_process_exit(frame, packed, JITFRAME_PROCESS_STEP_CONTINUE);
        }
        u64::from(JITFRAME_PROCESS_EXIT)
    }

    /// Spill the current activation and park on receive.
    ///
    /// `packed` stores `(resume_ip << 32) | y_len`.
    pub extern "C" fn shim_process_exit_wait(
        frame: *mut JitFrame,
        _code_ctx: u64,
        packed: u64,
        _unused0: u64,
        _unused1: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        unsafe {
            spill_process_exit(frame, packed, JITFRAME_PROCESS_STEP_WAIT);
        }
        u64::from(JITFRAME_PROCESS_EXIT)
    }

    unsafe fn process_ctx_from_frame<'a>(
        frame: *mut JitFrame,
    ) -> Option<&'a mut dreamvm_interp::ProcessBifCtx<'a>> {
        // SAFETY: frame is valid for the duration of JIT execution.
        let process_ctx = unsafe { (*frame).process_ctx };
        if process_ctx.is_null() {
            return None;
        }
        // SAFETY: process_ctx is installed by execute_jit for the duration of
        // the native call and points at the scheduler-owned ProcessBifCtx.
        Some(unsafe { &mut *(process_ctx as *mut dreamvm_interp::ProcessBifCtx<'a>) })
    }

    unsafe fn set_frame_interp_error(frame: *mut JitFrame, err: dreamvm_interp::InterpError) {
        match err {
            dreamvm_interp::InterpError::Exception(exc) => {
                let boxed = Box::new(exc);
                let raw = Box::into_raw(boxed) as *mut u8;
                // SAFETY: frame is valid by the shim ABI.
                unsafe {
                    (*frame).exception_ptr = raw;
                    (*frame).status = JITFRAME_EXCEPTION;
                }
            }
            _ => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
            }
        }
    }

    /// Process-aware `loop_rec` helper.
    ///
    /// Returns 1 when a message was written to `dst`, 0 when the mailbox scan is
    /// empty, and 2 when `frame.status` was set to exception or deopt.
    pub extern "C" fn shim_process_loop_rec_peek(
        frame: *mut JitFrame,
        _code_ctx: u64,
        dst: u64,
        _unused0: u64,
        _unused1: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        let Some(proc_ctx) = (unsafe { process_ctx_from_frame(frame) }) else {
            unsafe {
                (*frame).status = JITFRAME_DEOPT;
            }
            return 2;
        };
        match dreamvm_interp::process_jit_loop_rec_peek(proc_ctx) {
            Ok(Some(msg)) => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe { x_write(frame, dst as usize, msg) };
                1
            }
            Ok(None) => 0,
            Err(err) => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe { set_frame_interp_error(frame, err) };
                2
            }
        }
    }

    /// Process-aware `loop_rec_end` helper.
    ///
    /// Returns 0 on success and 2 when `frame.status` was set to exception or
    /// deopt. Reduction charging stays in generated code.
    pub extern "C" fn shim_process_loop_rec_end(
        frame: *mut JitFrame,
        _code_ctx: u64,
        _unused0: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        let Some(proc_ctx) = (unsafe { process_ctx_from_frame(frame) }) else {
            unsafe {
                (*frame).status = JITFRAME_DEOPT;
            }
            return 2;
        };
        match dreamvm_interp::process_jit_loop_rec_end(proc_ctx) {
            Ok(()) => 0,
            Err(err) => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe { set_frame_interp_error(frame, err) };
                2
            }
        }
    }

    /// Process-aware local-pid `send` helper.
    ///
    /// Returns 0 on success and 2 when `frame.status` was set to exception or
    /// deopt. Unsupported dynamic send shapes are surfaced as deopt so generated
    /// code exits at the current instruction and the interpreter executes `Send`.
    pub extern "C" fn shim_process_send(
        frame: *mut JitFrame,
        _code_ctx: u64,
        _unused0: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        let Some(proc_ctx) = (unsafe { process_ctx_from_frame(frame) }) else {
            unsafe {
                (*frame).status = JITFRAME_DEOPT;
            }
            return 2;
        };
        // SAFETY: frame.x_regs points at the execute_jit-owned X slab.
        let x_regs = unsafe { std::slice::from_raw_parts_mut((*frame).x_regs, X_REG_COUNT) };
        match dreamvm_interp::process_jit_send(proc_ctx, x_regs) {
            Ok(()) => 0,
            Err(err) => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe { set_frame_interp_error(frame, err) };
                2
            }
        }
    }

    /// Process-aware `remove_message` helper.
    ///
    /// Returns 0 on success and 2 when `frame.status` was set to exception or
    /// deopt. The matched message is read from X0 before the helper consumes the
    /// mailbox slot so seq-trace RECEIVE events see the same term as the
    /// interpreter path.
    pub extern "C" fn shim_process_remove_message(
        frame: *mut JitFrame,
        _code_ctx: u64,
        _unused0: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        let Some(proc_ctx) = (unsafe { process_ctx_from_frame(frame) }) else {
            unsafe {
                (*frame).status = JITFRAME_DEOPT;
            }
            return 2;
        };
        // SAFETY: frame is valid by the shim ABI.
        let matched = unsafe { x_read(frame, 0) };
        match dreamvm_interp::process_jit_remove_message(proc_ctx, &matched) {
            Ok(()) => 0,
            Err(err) => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe { set_frame_interp_error(frame, err) };
                2
            }
        }
    }

    /// Process-aware `wait` signal-drain helper.
    ///
    /// Returns 0 on success and 2 when `frame.status` was set to exception or
    /// deopt. Generated code emits the actual process-exit wait status after this
    /// prelude succeeds.
    pub extern "C" fn shim_process_wait_drain(
        frame: *mut JitFrame,
        _code_ctx: u64,
        _unused0: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        // SAFETY: frame is valid by the shim ABI.
        let Some(proc_ctx) = (unsafe { process_ctx_from_frame(frame) }) else {
            unsafe {
                (*frame).status = JITFRAME_DEOPT;
            }
            return 2;
        };
        match dreamvm_interp::process_jit_wait(proc_ctx) {
            Ok(()) => 0,
            Err(err) => {
                // SAFETY: frame is valid by the shim ABI.
                unsafe { set_frame_interp_error(frame, err) };
                2
            }
        }
    }

    // -----------------------------------------------------------------------
    // Shim: BIF dispatch
    // -----------------------------------------------------------------------

    /// Dispatch a 2-argument BIF.
    ///
    /// `bif_raw` = BifRef inner index.
    /// `ab_packed` = `(a_idx << 16) | b_idx` (X-register indices).
    /// `dst_idx` = destination X-register index (low 16 bits) | `guarded << 16`.
    ///
    /// When the BIF fails:
    /// - `guarded == 0` (fail label == 0): set `frame.exception_ptr` + `frame.status`;
    ///   the JIT will branch to `deopt_block` which returns `JITFRAME_EXCEPTION`.
    /// - `guarded != 0` (fail label != 0): do NOT set `exception_ptr`; the BIF
    ///   failure is a guard branch, not a raised exception. The JIT branches to
    ///   the guard fail label and continues executing normally.
    ///
    /// In both cases return 1 to signal the failure branch.
    pub extern "C" fn shim_bif2(
        frame: *mut JitFrame,
        _code_ctx: u64,
        bif_raw: u64,
        ab_packed: u64,
        dst_raw: u64,
    ) -> u64 {
        let a_idx = ((ab_packed >> 16) & 0xffff) as usize;
        let b_idx = (ab_packed & 0xffff) as usize;
        let dst = (dst_raw & 0xffff) as usize;
        let guarded = (dst_raw >> 16) != 0;
        let bif_ref = BifRef::new(bif_raw as u32);
        // SAFETY: the entry installed a live BIF table in the call-scoped frame.
        let bif_table = unsafe { &*(*frame).bif_table };

        // SAFETY: frame is valid.
        let a = unsafe { x_read(frame, a_idx) };
        let b = unsafe { x_read(frame, b_idx) };

        let args = [a, b];
        let outcome = unsafe { dispatch_bif_accounted(frame, bif_table, bif_ref, &args) };
        match outcome {
            NativeOutcome::Return(result) => {
                // SAFETY: frame is valid.
                unsafe { x_write(frame, dst, result) };
                0
            }
            NativeOutcome::Trap(future) => {
                // #208: a JIT'd BIF shim CANNOT carry a `TrapFuture` across the C
                // ABI, so a trapping BIF must be served by the INTERPRETER, whose
                // full suspend/resume machinery (`InterpError::Trapped`) parks the
                // process and resumes it at the post-call IP. Deopt to it: set
                // `JITFRAME_DEOPT` and return the failure sentinel, which (for a
                // trapping BIF -- always UNGUARDED, never a guard test) routes to
                // `deopt_block` and returns `JITFRAME_DEOPT`. `execute_jit`
                // reinterprets from the saved args; the region is PURE up to this
                // BIF (the transitive-purity pre-scan), and a `Trap` return means
                // the BIF's effect has NOT happened yet (it is suspended), so the
                // interp re-run re-dispatches it and suspends/resumes IDENTICALLY
                // to a pure-interp run -- exactly the trap semantics #208 requires.
                //
                // This path is structurally UNREACHABLE through real `.beam`
                // bytecode: trapping BIFs (recv/send/accept/pg/io) are emitted as
                // `call_ext`, never as the `bif`/`gc_bif` opcodes these shims
                // serve, and the JIT deopts a `call_ext` whose target is a BIF
                // (not a compiled JIT function). The `compile`-time reject
                // (`unsupported_name`, `bif_may_trap`) keeps any such op
                // interpreter-only as the primary guard; this arm is
                // defense-in-depth so a future misclassification DEGRADES to the
                // interpreter instead of PANICKING the VM (resilience.md: a
                // crashing VM is worse than a typed degrade). No effect is lost:
                // dropping the un-polled future is sound because the interp re-run
                // rebuilds it.
                drop(future);
                // SAFETY: frame is valid.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
            NativeOutcome::Yielding(continuation) => {
                // CPU continuations are process-owned and cannot cross this C
                // ABI. Deopt: the interpreter re-dispatches the same opcode and
                // parks the continuation on the process. `erlang:length/1` is a
                // `gc_bif` and does yield, so this reaches a list long enough to
                // exceed one slice; the BIF is pure, so re-running its first
                // slice under the interpreter is observationally identical
                // apart from that slice's reductions being charged twice.
                drop(continuation);
                // SAFETY: frame is valid.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
            NativeOutcome::AwaitMailbox(spec) => {
                // Like Trap (above): a JIT'd shim cannot carry the mailbox-await
                // state across the C ABI, so DEOPT to the interpreter, whose
                // slot-entry resolution owns the await. Dropping `spec` is sound
                // -- the interp re-run re-dispatches the BIF and re-parks
                // identically. Structurally unreachable through real bytecode
                // (awaiting BIFs are `call_ext`, never the `bif`/`gc_bif` opcodes
                // these shims serve), so this is defense-in-depth (resilience.md:
                // degrade to the interpreter, never panic the VM).
                drop(spec);
                // SAFETY: frame is valid.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
            NativeOutcome::ApplyFunCall { .. } => {
                unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
            }
            NativeOutcome::Except(exc) => {
                if !guarded {
                    // Unguarded BIF failure: propagate as exception.
                    let boxed = Box::new(exc);
                    let raw = Box::into_raw(boxed) as *mut u8;
                    // SAFETY: frame is valid.
                    unsafe {
                        (*frame).exception_ptr = raw;
                        (*frame).status = JITFRAME_EXCEPTION;
                    }
                }
                // guarded: just return 1; caller branches to fail label. No exception object
                // to propagate -- the guard simply "did not match."
                1
            }
        }
    }

    /// Dispatch a 1-argument BIF.
    ///
    /// `bif_raw` = BifRef inner index.
    /// `a_idx` = argument X-register index.
    /// `dst_raw` = destination X-register index (low 16 bits) | `guarded << 16`.
    ///
    /// Same guarded semantics as `shim_bif2`.
    pub extern "C" fn shim_bif1(
        frame: *mut JitFrame,
        _code_ctx: u64,
        bif_raw: u64,
        a_idx: u64,
        dst_raw: u64,
    ) -> u64 {
        let dst = (dst_raw & 0xffff) as usize;
        let guarded = (dst_raw >> 16) != 0;
        let bif_ref = BifRef::new(bif_raw as u32);
        // SAFETY: the entry installed a live BIF table in the call-scoped frame.
        let bif_table = unsafe { &*(*frame).bif_table };

        // SAFETY: frame is valid.
        let a = unsafe { x_read(frame, a_idx as usize) };

        let args = [a];
        let outcome = unsafe { dispatch_bif_accounted(frame, bif_table, bif_ref, &args) };
        match outcome {
            NativeOutcome::Return(result) => {
                // SAFETY: frame is valid.
                unsafe { x_write(frame, dst, result) };
                0
            }
            NativeOutcome::Trap(future) => {
                // #208: see `shim_bif2` -- a trapping BIF deopts to the
                // interpreter, whose suspend/resume machinery handles the trap
                // identically. Structurally unreachable (trap BIFs are `call_ext`,
                // not `bif`/`gc_bif`), and gated at compile time by
                // `bif_may_trap`; this is defense-in-depth converting a would-be
                // panic into a safe degrade.
                drop(future);
                // SAFETY: frame is valid.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
            NativeOutcome::Yielding(continuation) => {
                // See `shim_bif2`: deopt so the interpreter owns the park.
                // `erlang:length/1` reaches here for a list longer than one
                // slice.
                drop(continuation);
                // SAFETY: frame is valid.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
            NativeOutcome::AwaitMailbox(spec) => {
                // Like Trap (above): a JIT'd shim cannot carry the mailbox-await
                // state across the C ABI, so DEOPT to the interpreter, whose
                // slot-entry resolution owns the await. Dropping `spec` is sound
                // -- the interp re-run re-dispatches the BIF and re-parks
                // identically. Structurally unreachable through real bytecode
                // (awaiting BIFs are `call_ext`, never the `bif`/`gc_bif` opcodes
                // these shims serve), so this is defense-in-depth (resilience.md:
                // degrade to the interpreter, never panic the VM).
                drop(spec);
                // SAFETY: frame is valid.
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
            NativeOutcome::ApplyFunCall { .. } => {
                unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
            }
            NativeOutcome::Except(exc) => {
                if !guarded {
                    // Unguarded BIF failure: propagate as exception.
                    let boxed = Box::new(exc);
                    let raw = Box::into_raw(boxed) as *mut u8;
                    // SAFETY: frame is valid.
                    unsafe {
                        (*frame).exception_ptr = raw;
                        (*frame).status = JITFRAME_EXCEPTION;
                    }
                }
                1
            }
        }
    }

    /// Static `call_ext erlang:++/2` over X0 and X1, writing the result to X0.
    ///
    /// This is the JIT analogue of the interpreter's direct static append path.
    /// Success stays native and charges the append body's raw reduction cost.
    /// Failure deopts instead of manufacturing a native exception so the
    /// interpreter re-run raises through the canonical `CallExt` stacktrace path.
    pub extern "C" fn shim_append_call_ext(
        frame: *mut JitFrame,
        _code_ctx: u64,
        _unused0: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let result = unsafe {
            let x_ptr = (*frame).x_regs;
            let left = &*x_ptr.add(0);
            let right = &*x_ptr.add(1);
            dreamvm_bif_erlang::dispatch_append_op_direct(left, right)
        };

        match result {
            Ok((dreamvm_bif_erlang::AppendOpDirectResult::KeepLeft, raw_cost)) => {
                unsafe { charge_raw_reductions(frame, raw_cost) };
                0
            }
            Ok((dreamvm_bif_erlang::AppendOpDirectResult::Value(term), raw_cost)) => {
                unsafe {
                    charge_raw_reductions(frame, raw_cost);
                    x_write(frame, 0, term);
                }
                0
            }
            Err((_exc, _raw_cost)) => {
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
        }
    }

    /// Checked `call_ext counters:add/3` over X0 through X2.
    ///
    /// The shared BIF seam validates every term before its atomic update. A
    /// validation failure therefore deopts with no observable progress, so the
    /// interpreter can re-run the call and build the canonical exception frame.
    /// Success installs the shared canonical `ok` result and charges the BIF
    /// body's flat raw reduction cost. The generated caller separately charges
    /// the `CallExt` instruction itself.
    pub extern "C" fn shim_counters_add_call_ext(
        frame: *mut JitFrame,
        _code_ctx: u64,
        _unused0: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let result = unsafe {
            let x_ptr = (*frame).x_regs;
            dreamvm_bif_erlang::counters_add_checked(&*x_ptr.add(0), &*x_ptr.add(1), &*x_ptr.add(2))
        };

        match result {
            Ok(ok) => {
                unsafe {
                    charge_raw_reductions(frame, 1);
                    x_write(frame, 0, ok);
                }
                0
            }
            Err(_exc) => {
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
        }
    }

    /// Static `call_ext erlang:++/2` with a known nil RHS and unchanged
    /// accumulator register.
    ///
    /// Validates `X[src] ++ []`, charges the append walk cost, and leaves the
    /// source register unchanged on the usual keep-left result. Failure deopts so
    /// the interpreter re-run raises through the canonical `CallExt` path.
    pub extern "C" fn shim_append_nil_rhs_x(
        frame: *mut JitFrame,
        _code_ctx: u64,
        src_x: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let result = unsafe {
            let src = src_x as usize;
            if src >= X_REG_COUNT {
                (*frame).status = JITFRAME_DEOPT;
                return 1;
            }
            let x_ptr = (*frame).x_regs;
            let left = &*x_ptr.add(src);
            let right = Term::nil();
            dreamvm_bif_erlang::dispatch_append_op_direct(left, &right)
        };

        match result {
            Ok((dreamvm_bif_erlang::AppendOpDirectResult::KeepLeft, raw_cost)) => {
                unsafe { charge_raw_reductions(frame, raw_cost) };
                0
            }
            Ok((dreamvm_bif_erlang::AppendOpDirectResult::Value(term), raw_cost)) => {
                unsafe {
                    charge_raw_reductions(frame, raw_cost);
                    x_write(frame, src_x as usize, term);
                }
                0
            }
            Err((_exc, _raw_cost)) => {
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
        }
    }

    /// Static nil-RHS append with per-frame validation caching.
    ///
    /// The compiler emits this only when it proves the source X register is not
    /// overwritten outside the keep-left append window. The raw-word key is an
    /// extra guard against unexpected register changes inside the same frame.
    pub extern "C" fn shim_append_nil_rhs_cached_x(
        frame: *mut JitFrame,
        _code_ctx: u64,
        src_x: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let result = unsafe {
            let src = src_x as usize;
            if src >= X_REG_COUNT {
                (*frame).status = JITFRAME_DEOPT;
                return 1;
            }
            let x_ptr = (*frame).x_regs;
            let left = &*x_ptr.add(src);
            let left_word = term_raw_word(left);

            if (*frame).append_nil_cache_valid != 0
                && (*frame).append_nil_cache_src == src
                && (*frame).append_nil_cache_word == left_word
            {
                charge_raw_reductions(frame, (*frame).append_nil_cache_raw_cost);
                return 0;
            }

            let right = Term::nil();
            let result = dreamvm_bif_erlang::dispatch_append_op_direct(left, &right);
            (src, left_word, result)
        };

        let (src, left_word, result) = result;
        match result {
            Ok((dreamvm_bif_erlang::AppendOpDirectResult::KeepLeft, raw_cost)) => {
                unsafe {
                    charge_raw_reductions(frame, raw_cost);
                    (*frame).append_nil_cache_src = src;
                    (*frame).append_nil_cache_word = left_word;
                    (*frame).append_nil_cache_raw_cost = raw_cost;
                    (*frame).append_nil_cache_valid = 1;
                }
                0
            }
            Ok((dreamvm_bif_erlang::AppendOpDirectResult::Value(term), raw_cost)) => {
                unsafe {
                    charge_raw_reductions(frame, raw_cost);
                    (*frame).append_nil_cache_valid = 0;
                    x_write(frame, src, term);
                }
                0
            }
            Err((_exc, _raw_cost)) => {
                unsafe {
                    (*frame).status = JITFRAME_DEOPT;
                }
                1
            }
        }
    }

    /// Subtract a raw StandardCost-compatible BIF charge from the live frame.
    ///
    /// The JIT currently runs with `StandardCost` only, whose BIF cost multiplier
    /// is 1:1. Clamp to `i32::MAX` so pathological BIF reports saturate the same
    /// direction as an over-spent interpreter budget.
    unsafe fn charge_raw_reductions(frame: *mut JitFrame, raw_cost: u32) {
        if raw_cost == 0 {
            return;
        }
        let cost = raw_cost.min(i32::MAX as u32) as i32;
        unsafe {
            (*frame).fcalls = (*frame).fcalls.saturating_sub(cost);
        }
    }

    /// Dispatch a registry BIF while charging the live JIT frame with the same
    /// descriptor and body-computed costs as the interpreter. JIT execution is
    /// currently StandardCost-only, so raw registry reductions scale 1:1.
    unsafe fn dispatch_bif_accounted(
        frame: *mut JitFrame,
        bif_table: &dreamvm_bif_erlang::BifTable,
        bif: BifRef,
        args: &[Term],
    ) -> NativeOutcome {
        unsafe { charge_raw_reductions(frame, bif_table.reduction_cost(bif, args)) };
        let outcome = bif_table.dispatch(bif, args);
        unsafe {
            charge_raw_reductions(
                frame,
                dreamvm_error::extra_reductions::take_extra_reductions(),
            )
        };
        outcome
    }

    // -----------------------------------------------------------------------
    // Shim: Comparison
    // -----------------------------------------------------------------------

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

    /// `is_ge`: returns 1 if a >= b, 0 if not. Uses arithmetic comparison
    /// (`Term::cmp_arith`, OTP `exact == 0`): `1 >= 1.0` is true.
    pub extern "C" fn shim_is_ge(
        frame: *mut JitFrame,
        _ctx: u64,
        a_enc: u64,
        b_enc: u64,
        _unused: u64,
    ) -> u64 {
        let a = unsafe { decode_operand(frame, a_enc) };
        let b = unsafe { decode_operand(frame, b_enc) };
        if a.cmp_arith(&b) != std::cmp::Ordering::Less {
            1
        } else {
            0
        }
    }

    /// `is_lt`: returns 1 if a < b, 0 if not. Uses arithmetic comparison
    /// (`Term::cmp_arith`, OTP `exact == 0`): `1 < 1.0` is false.
    pub extern "C" fn shim_is_lt(
        frame: *mut JitFrame,
        _ctx: u64,
        a_enc: u64,
        b_enc: u64,
        _unused: u64,
    ) -> u64 {
        let a = unsafe { decode_operand(frame, a_enc) };
        let b = unsafe { decode_operand(frame, b_enc) };
        if a.cmp_arith(&b) == std::cmp::Ordering::Less {
            1
        } else {
            0
        }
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
        // SAFETY: `Term` is repr(transparent) over u64; this only copies the
        // tagged word and does not transfer ownership.
        let word = unsafe { ptr::read((&v as *const Term).cast::<u64>()) };
        if word & TAG_MASK == SMALL_TAG {
            return 1;
        }
        if matches!(v.view(), ReprView::Int(_) | ReprView::BigInt(_)) {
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
        if matches!(v.view(), ReprView::Atom(_)) {
            1
        } else {
            0
        }
    }

    // -----------------------------------------------------------------------
    // Shim: additional single-operand type-test predicates
    //
    // Each mirrors the corresponding interpreter guard in
    // `dreamvm-interp::dispatch::guards` EXACTLY (same `ReprView` match or the
    // same `Term::is_*` single-source-of-truth call), so a JIT'd function
    // observes BEAM-identical guard semantics. Returns 1 if the predicate
    // holds (continue), 0 if it fails (caller branches to the fail label) --
    // the same convention as `shim_is_integer` / `shim_is_atom`.
    // -----------------------------------------------------------------------

    /// `is_pid`: returns 1 if src is a pid. Mirrors `guards::is_pid`.
    pub extern "C" fn shim_is_pid(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Pid(_)))
    }

    /// `is_nil`: returns 1 if src is nil (the empty list). Mirrors `guards::is_nil`.
    pub extern "C" fn shim_is_nil(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Nil))
    }

    /// `is_list`: returns 1 if src is nil or a cons. Mirrors `guards::is_list`.
    pub extern "C" fn shim_is_list(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Nil | ReprView::Cons(_, _)))
    }

    /// `is_nonempty_list`: returns 1 if src is a cons. Mirrors `guards::is_nonempty_list`.
    pub extern "C" fn shim_is_nonempty_list(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Cons(_, _)))
    }

    /// `is_tuple`: returns 1 if src is a tuple. Mirrors `guards::is_tuple`.
    pub extern "C" fn shim_is_tuple(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Tuple(_)))
    }

    /// `is_map`: returns 1 if src is a map. Mirrors `guards::is_map`, which uses
    /// `Term::is_map` as the single source of truth (covers both the small-map
    /// `Map` and the large-map `HamtMap` representations -- a `ReprView::Map`
    /// match alone would wrongly fail `is_map/1` on maps above the small-map
    /// limit).
    pub extern "C" fn shim_is_map(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(v.is_map())
    }

    /// `is_float`: returns 1 if src is a float. Mirrors `guards::is_float`.
    pub extern "C" fn shim_is_float(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Float(_)))
    }

    /// `is_number`: returns 1 if src is an integer, bignum, or float. Mirrors
    /// `guards::is_number`.
    pub extern "C" fn shim_is_number(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(
            v.view(),
            ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_)
        ))
    }

    /// `is_binary`: returns 1 if src is a (byte-aligned) binary. Mirrors
    /// `guards::is_binary` -- note this is `Repr::Binary` only, NOT the
    /// bitstring superset (a sub-byte `BitBinary` fails `is_binary/1`).
    pub extern "C" fn shim_is_binary(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Binary(_)))
    }

    /// `is_reference`: returns 1 if src is a reference. Mirrors
    /// `guards::is_reference` -- which accepts BOTH `Ref` and `Resource` (a NIF
    /// resource is reference-shaped to `is_reference/1`).
    pub extern "C" fn shim_is_reference(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Ref(_) | ReprView::Resource(_)))
    }

    /// `is_port`: returns 1 if src is a port. Mirrors `guards::is_port`.
    pub extern "C" fn shim_is_port(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Port(_)))
    }

    /// `is_function`: returns 1 if src is a fun (arity-agnostic). Mirrors
    /// `guards::is_function` (`ReprView::Fun`).
    pub extern "C" fn shim_is_function(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Fun(_)))
    }

    /// `is_boolean`: returns 1 if src is the atom `true` or `false`. Mirrors
    /// `guards::is_boolean` through the shared exact boolean-atom projection.
    pub extern "C" fn shim_is_boolean(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(v.as_boolean().is_some())
    }

    /// `is_bitstring`: returns 1 if src is a bitstring -- the SUPERSET of
    /// `is_binary` (byte-aligned `Binary` OR sub-byte `BitBinary`). Mirrors
    /// `guards::is_bitstring`.
    pub extern "C" fn shim_is_bitstring(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(
            v.view(),
            ReprView::Binary(_) | ReprView::BitBinary(_)
        ))
    }

    /// `is_function2`: returns 1 if src is a fun of EXACTLY `arity_enc` arguments.
    /// Mirrors the interpreter's `op_is_function2` (`ReprView::Fun` with
    /// `f.arity == req_arity`). Both operands ride the standard operand encoding;
    /// the required arity is a literal `Int` term. A non-`Int` arity returns 0
    /// (fail) here -- the interpreter raises `badarg` for that shape, but the
    /// pre-scan deopts any non-literal arity, so the shim only ever sees a literal
    /// `Int` and the divergent path is unreachable for real bytecode.
    pub extern "C" fn shim_is_function2(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        arity_enc: u64,
        _unused: u64,
    ) -> u64 {
        let req_arity = match unsafe { decode_operand(frame, arity_enc) }.view() {
            ReprView::Int(n) => n,
            _ => return 0, // pre-scan deopts a non-Int arity; unreachable here
        };
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Fun(f) if f.arity as i64 == req_arity))
    }

    /// `test_arity`: returns 1 if src is a tuple of EXACTLY `arity` elements.
    /// Mirrors `guards::test_arity` (`ReprView::Tuple(elems)` with
    /// `elems.len() == arity`). View-only -- no element access, so no GC
    /// safepoint. `arity` is the instruction's literal `u32` field, passed
    /// directly as the third argument (not an operand encoding).
    pub extern "C" fn shim_test_arity(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        arity: u64,
        _unused: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(matches!(v.view(), ReprView::Tuple(elems) if elems.len() as u64 == arity))
    }

    // -----------------------------------------------------------------------
    // Shim: SelectVal
    // -----------------------------------------------------------------------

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

    /// Multi-way branch on a tuple's ARITY. Returns the target label number.
    ///
    /// Mirrors the interpreter's `op_select_tuple_arity`: if `src` is a tuple,
    /// match its element count against each case arity and return that case's
    /// label; a non-tuple, or no matching arity, returns the fail label. The
    /// case arities are pinned as `Term::int(arity)` so the `(Term, u32)`
    /// `pin_cases` machinery (and this slice decode) is shared with
    /// [`shim_select_val`]. Same `packed = (len << 32) | fail` encoding.
    pub extern "C" fn shim_select_tuple_arity(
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
        let arity = match v.view() {
            ReprView::Tuple(elems) => elems.len() as i64,
            _ => return fail_label, // not a tuple -> default branch
        };
        if cases_ptr == 0 || cases_len == 0 {
            return fail_label;
        }
        // SAFETY: cases_ptr was produced by `state.pin_cases` which keeps the
        // Vec alive in `CompiledFunction._pinned_cases`. The slice is valid.
        let cases: &[(Term, u32)] =
            unsafe { std::slice::from_raw_parts(cases_ptr as *const (Term, u32), cases_len) };
        for (case_arity, label) in cases {
            if matches!(case_arity.view(), ReprView::Int(n) if n == arity) {
                return *label as u64;
            }
        }
        fail_label
    }

    // -----------------------------------------------------------------------
    // Shims: read-only data access (S1a -- alloc-free, no GC safepoint)
    //
    // Each reads from an existing tuple/cons and writes ONE element into an
    // X-register. They allocate nothing, so a JIT'd leaf function running them
    // can never trigger GC mid-execution -> no stack map is needed (the
    // allocating PutList/PutTuple are S1b, which DO need stack maps). On a shape
    // mismatch (a non-tuple / non-cons / out-of-bounds index -- unreachable for
    // well-formed guarded bytecode) the shim returns 1 to DEOPT: the runtime
    // re-runs the whole leaf function in the interpreter from the original args
    // (`JITFRAME_DEOPT => call_function`), which raises the faithful
    // badmatch/badarg. Leaf functions are side-effect-free, so the re-run is
    // sound. Returns 0 on success (continue), 1 on mismatch (deopt). Y-register
    // src/dst are deopted by the pre-scan, so only X-registers reach here.
    // -----------------------------------------------------------------------

    /// `get_tuple_element {src, index, dst}` -- `dst = element[index]` of the
    /// tuple in `src`. Deopts if `src` is not a tuple or `index` is out of
    /// bounds. Mirrors `dispatch::data::get_tuple_element`.
    pub extern "C" fn shim_get_tuple_element(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        index: u64,
        dst_idx: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        let elem = match v.view() {
            ReprView::Tuple(elems) => match elems.get(index as usize) {
                Some(e) => e.clone(),
                None => return 1, // index out of bounds -> deopt
            },
            _ => return 1, // not a tuple -> deopt
        };
        unsafe { x_write(frame, dst_idx as usize, elem) };
        0
    }

    /// `get_hd {src, dst}` -- `dst = head(src)` for a cons. Deopts on a non-cons.
    /// Mirrors `dispatch::data::get_hd`.
    pub extern "C" fn shim_get_hd(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        dst_idx: u64,
        _unused: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        let head = match v.view() {
            ReprView::Cons(h, _) => h.clone(),
            _ => return 1, // not a cons -> deopt
        };
        unsafe { x_write(frame, dst_idx as usize, head) };
        0
    }

    /// `get_tl {src, dst}` -- `dst = tail(src)` for a cons. Deopts on a non-cons.
    /// Mirrors `dispatch::data::get_tl`.
    pub extern "C" fn shim_get_tl(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        dst_idx: u64,
        _unused: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        let tail = match v.view() {
            ReprView::Cons(_, t) => t.clone(),
            _ => return 1, // not a cons -> deopt
        };
        unsafe { x_write(frame, dst_idx as usize, tail) };
        0
    }

    /// `get_list {src, hd, tl}` -- `hd = head(src); tl = tail(src)` for a cons.
    /// Deopts on a non-cons. Mirrors `dispatch::data::get_list`. `hd`/`tl` are
    /// packed into one argument (`(hd << 32) | tl`) since the shim ABI has only
    /// three value slots and `src_enc` takes one.
    pub extern "C" fn shim_get_list(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        hd_tl_packed: u64,
        _unused: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        let (head, tail) = match v.view() {
            ReprView::Cons(h, t) => (h.clone(), t.clone()),
            _ => return 1, // not a cons -> deopt
        };
        // Each 32-bit field carries a Y-destination flag in its top bit; the
        // source was already read+cloned above, so writing back to an aliasing
        // register (sieve's `tl == src == x0`) is safe.
        let hd_field = (hd_tl_packed >> 32) as u32;
        let tl_field = (hd_tl_packed & 0xffff_ffff) as u32;
        unsafe { get_list_store(frame, hd_field, head) };
        unsafe { get_list_store(frame, tl_field, tail) };
        0
    }

    /// Store one `get_list` result into the X or Y register named by a packed
    /// destination field (see [`GETLIST_DST_Y_FLAG`]).
    ///
    /// # Safety
    ///
    /// `frame` must be valid; the target slot holds an initialized `Term`.
    unsafe fn get_list_store(frame: *mut JitFrame, field: u32, value: Term) {
        let idx = (field & !GETLIST_DST_Y_FLAG) as usize;
        if field & GETLIST_DST_Y_FLAG != 0 {
            unsafe { y_write(frame, idx, value) };
        } else {
            unsafe { x_write(frame, idx, value) };
        }
    }

    // -----------------------------------------------------------------------
    // Shim: allocating data construction (S1b)
    //
    // Builds a new cons/tuple into the process arena and writes it to `dst`.
    // SAFE without a GC stack map: DREAM's GC is SLOT-BOUNDARY only (never
    // mid-instruction -- `charge_alloc_words` just counts; the only collector
    // trigger is the scheduler's slot-boundary GC). So this allocation is
    // IDENTICAL to the interpreter's `dispatch::data::put_*` -- it bumps the same
    // slot-collected arena, and by the time GC runs (next slot boundary, after
    // the JIT leaf function has returned) the result lives in the stored
    // X-registers, which the existing rootset covers. (Live-VM GC-survival is an
    // S7 integration concern; the JIT is standalone today.) Never fails -> the
    // shim returns 0 and the codegen does not branch. Y src/dst deopted by the
    // pre-scan.
    // -----------------------------------------------------------------------

    /// `put_list {head, tail, dst}` -- allocate `[head | tail]` into the arena
    /// and write it to `dst`. Mirrors `dispatch::data::put_list`.
    pub extern "C" fn shim_put_list(
        frame: *mut JitFrame,
        _ctx: u64,
        head_enc: u64,
        tail_enc: u64,
        dst_idx: u64,
    ) -> u64 {
        let head = unsafe { decode_operand(frame, head_enc) };
        let tail = unsafe { decode_operand(frame, tail_enc) };
        let cons = Term::cons(head, tail);
        unsafe { x_write(frame, dst_idx as usize, cons) };
        0
    }

    /// Fairness backstop for the native list-filter shim: the maximum number of
    /// source cells a single `shim_filter_rem_ne_zero` call scans before it
    /// deopts to the interpreter.
    ///
    /// Why a backstop and not the old hard 8192 cap: the shim charges reductions
    /// for every cell it processes, so a long filter DOES burn its budget and the
    /// enclosing region yields right after -- the only fairness cost of a long
    /// scan is the LATENCY of one uninterrupted call, not starvation. The old
    /// 8192 cap, by contrast, returned `JITFRAME_DEOPT` on a merely-long (but
    /// well-typed) list; the interpreted re-run then re-entered `try_call` per
    /// recursive helper step, and after `JIT_DEOPT_DEMOTE_THRESHOLD` deopts the
    /// helper was marked `interpreter_only` PERMANENTLY -- forcing every
    /// subsequent (including short) filter call in the run onto the interpreter.
    /// That demotion cascade is the sieve N>=12000 residual (per-prime cost jumps
    /// ~7x once the first candidate list exceeds the cap). Raising the cap above
    /// the sieve targets keeps the common case fully native (no deopt, no
    /// demote); a genuinely pathological list (> backstop) still bounds
    /// uninterrupted work and falls to the interpreter's own per-reduction
    /// yields via the existing demote-after-16.
    ///
    /// The per-slot-fair, arbitrarily-long filter (yield mid-list, resume) needs
    /// the native-resume machinery (#25) and is folded into that lane; this
    /// backstop is the standalone intermediate. Env-overridable via
    /// `DREAM_JIT_FILTER_MAX_CELLS` for a tighter fairness bound or a larger
    /// native window.
    pub(crate) const DEFAULT_FILTER_MAX_CELLS: usize = 65_536;

    fn filter_rem_ne_zero_max_cells() -> usize {
        static MAX: OnceLock<usize> = OnceLock::new();
        *MAX.get_or_init(|| {
            std::env::var("DREAM_JIT_FILTER_MAX_CELLS")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_FILTER_MAX_CELLS)
        })
    }

    /// Native body for the compiler-generated list comprehension helper:
    /// `[X || X <- List, X rem P =/= 0]`.
    ///
    /// This shim fuses the helper's recursive `test_heap`/`put_list` sequence.
    /// It therefore reserves the complete output before constructing the first
    /// cons cell. A failed reservation leaves the arguments untouched so the
    /// scheduler can collect and retry through the interpreter.
    pub extern "C" fn shim_filter_rem_ne_zero(
        frame: *mut JitFrame,
        ctx: u64,
        list_idx: u64,
        divisor_idx: u64,
        cost_pack: u64,
    ) -> u64 {
        filter_rem_ne_zero_inner(
            frame,
            ctx,
            list_idx,
            divisor_idx,
            cost_pack,
            filter_rem_ne_zero_max_cells(),
        )
    }

    /// The filter body with an explicit fairness backstop `max_cells`, so the
    /// deopt-on-cap path is unit-testable without a 64K-cell list. `max_cells`
    /// bounds the source cells one call scans before deopting (see
    /// [`filter_rem_ne_zero_max_cells`]).
    pub(crate) fn filter_rem_ne_zero_inner(
        frame: *mut JitFrame,
        _ctx: u64,
        list_idx: u64,
        divisor_idx: u64,
        cost_pack: u64,
        max_cells: usize,
    ) -> u64 {
        let list = unsafe { decode_operand(frame, list_idx) };
        let divisor = unsafe { decode_operand(frame, divisor_idx) };
        let divisor = match divisor.view() {
            ReprView::Int(v) if v != 0 => v,
            _ => return u64::from(JITFRAME_DEOPT),
        };

        let mut cur = list;
        let mut kept = Vec::new();
        let mut scanned = 0usize;
        while let ReprView::Cons(head, tail) = cur.view() {
            scanned = scanned.saturating_add(1);
            if scanned > max_cells {
                return u64::from(JITFRAME_DEOPT);
            }

            let head_term = head.clone();
            let tail_term = tail.clone();
            let head_int = match head_term.view() {
                ReprView::Int(v) => v,
                _ => return u64::from(JITFRAME_DEOPT),
            };
            let rem = match head_int.checked_rem(divisor) {
                Some(v) => v,
                None => return u64::from(JITFRAME_DEOPT),
            };
            if rem != 0 {
                kept.push(head_term);
            }
            cur = tail_term;
        }

        if !matches!(cur.view(), ReprView::Nil) {
            return u64::from(JITFRAME_DEOPT);
        }

        let prefix = (cost_pack & 0xffff) as i32;
        let kept_tail = ((cost_pack >> 16) & 0xffff) as i32;
        let skip_tail = ((cost_pack >> 32) & 0xffff) as i32;
        let nil = ((cost_pack >> 48) & 0xffff) as i32;
        let kept_count = kept.len() as i32;
        let skip_count = scanned as i32 - kept_count;
        let charge = nil
            .saturating_add(kept_count.saturating_mul(prefix.saturating_add(kept_tail)))
            .saturating_add(skip_count.saturating_mul(prefix.saturating_add(skip_tail)));

        // One BEAM cons cell occupies two heap words. Preflight the fused
        // allocation as a single region; no frame state has changed yet, so a
        // deopt preserves this specialization's all-or-nothing contract.
        let heap_need = kept.len().saturating_mul(2);
        if !dreamvm_gc::request_young_capacity(heap_need) {
            return u64::from(JITFRAME_DEOPT);
        }

        let mut out = Term::nil();
        for head in kept.into_iter().rev() {
            out = Term::cons(head, out);
        }

        unsafe {
            (*frame).fcalls = (*frame).fcalls.saturating_sub(charge);
            x_write(frame, 0, out);
        }
        0
    }

    /// `put_tuple {dst, elements}` -- allocate a tuple of the given elements into
    /// the arena and write it to `dst`. The element operand encodings are pinned
    /// as a `&[u64]` slice (one per element); the shim decodes each from the
    /// frame, builds the tuple, and stores it. Mirrors `dispatch::data::put_tuple`.
    /// `packed = (count << 32) | dst_idx`. Slot-boundary GC, like `put_list`.
    pub extern "C" fn shim_put_tuple(
        frame: *mut JitFrame,
        _ctx: u64,
        elems_ptr: u64,
        packed: u64,
        _unused: u64,
    ) -> u64 {
        let count = (packed >> 32) as usize;
        let dst_idx = (packed & 0xffff_ffff) as usize;
        let tuple = if elems_ptr != 0 && count != 0 {
            // SAFETY: elems_ptr was produced by `state.pin_encodings`, which keeps
            // the Vec alive in `CompiledFunction._pinned_encodings`; the slice is
            // valid for `count` u64 encodings.
            let encs: &[u64] =
                unsafe { std::slice::from_raw_parts(elems_ptr as *const u64, count) };
            match encs {
                [a, b] => Term::tuple2(unsafe { decode_operand(frame, *a) }, unsafe {
                    decode_operand(frame, *b)
                }),
                [a, b, c] => Term::tuple3(
                    unsafe { decode_operand(frame, *a) },
                    unsafe { decode_operand(frame, *b) },
                    unsafe { decode_operand(frame, *c) },
                ),
                [a, b, c, d] => Term::tuple4(
                    unsafe { decode_operand(frame, *a) },
                    unsafe { decode_operand(frame, *b) },
                    unsafe { decode_operand(frame, *c) },
                    unsafe { decode_operand(frame, *d) },
                ),
                _ => {
                    let mut terms = Vec::with_capacity(count);
                    for &enc in encs {
                        terms.push(unsafe { decode_operand(frame, enc) });
                    }
                    Term::tuple(terms)
                }
            }
        } else {
            Term::tuple(Vec::new())
        };
        unsafe { x_write(frame, dst_idx, tuple) };
        0
    }

    // -----------------------------------------------------------------------
    // Shim: bit-syntax match (bs_start_match3/4 + bs_match)
    //
    // JITs the binary-parse field walk (`<<F:32, Rest/binary>>` over a match
    // context threaded linearly through a self-recursive loop). The context box
    // lives in a frame register (the rootset) and is advanced IN PLACE via the
    // interpreter's own `run_bs_match_commands` core, so a native field walk
    // decodes byte-identically to the interpreter with zero per-field
    // interpreter dispatch. Slot-boundary GC only, like `put_tuple`.
    // -----------------------------------------------------------------------

    /// A mutable borrow of the register slot named by operand encoding `enc`, or
    /// `None` for a literal (no slot) or an out-of-range index.
    ///
    /// # Safety
    ///
    /// `frame` must be valid; the returned borrow must not outlive the frame and
    /// must not alias another live borrow of the same slot.
    unsafe fn reg_slot_mut<'a>(frame: *mut JitFrame, enc: u64) -> Option<&'a mut Term> {
        if enc & LIT_FLAG != 0 {
            return None;
        }
        if enc & Y_REG_FLAG != 0 {
            let idx = (enc & !Y_REG_FLAG) as usize;
            let y_len = unsafe { (*frame).y_len };
            if idx >= y_len {
                return None;
            }
            // SAFETY: idx < y_len; the slot holds an initialized Term.
            Some(unsafe { &mut *(*frame).y_regs.add(y_len - 1 - idx) })
        } else {
            let idx = enc as usize;
            if idx >= X_REG_COUNT {
                return None;
            }
            // SAFETY: idx < X_REG_COUNT; the slot holds an initialized Term.
            Some(unsafe { &mut *(*frame).x_regs.add(idx) })
        }
    }

    /// Write `value` to the register named by operand encoding `enc` (X or Y).
    /// A literal encoding is a no-op (a match-context dst is always a register).
    ///
    /// # Safety
    ///
    /// `frame` must be valid.
    unsafe fn write_reg_enc(frame: *mut JitFrame, enc: u64, value: Term) {
        if enc & LIT_FLAG != 0 {
            return;
        }
        if enc & Y_REG_FLAG != 0 {
            // SAFETY: frame is valid.
            unsafe { y_write(frame, (enc & !Y_REG_FLAG) as usize, value) };
        } else {
            // SAFETY: frame is valid.
            unsafe { x_write(frame, enc as usize, value) };
        }
    }

    /// Apply the extracted-field writes a `bs_match` produced, routing each to
    /// its X or Y register.
    ///
    /// # Safety
    ///
    /// `frame` must be valid.
    unsafe fn apply_bs_writes(frame: *mut JitFrame, writes: dreamvm_interp::BsMatchWrites) {
        for (reg, term) in writes {
            match reg {
                // SAFETY: frame is valid.
                Register::X(i) => unsafe { x_write(frame, i as usize, term) },
                // SAFETY: frame is valid.
                Register::Y(i) => unsafe { y_write(frame, i as usize, term) },
            }
        }
    }

    /// Build or resume a match context for `bs_start_match3` and
    /// `bs_start_match4`. Mirrors `dispatch::binary::start_match`.
    ///
    /// `src_enc` and `dst_enc` are operand encodings. `mode` is one for the
    /// allocation-free resume form and zero for a fresh start. Returns zero on
    /// success and one when a fresh-start source is not a bitstring.
    pub extern "C" fn shim_bs_start_match(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        dst_enc: u64,
        mode: u64,
    ) -> u64 {
        if mode != 0 {
            if src_enc == dst_enc {
                return 0;
            }
            // SAFETY: frame is valid.
            let value = unsafe { decode_operand(frame, src_enc) };
            // SAFETY: frame is valid.
            unsafe { write_reg_enc(frame, dst_enc, value) };
            return 0;
        }
        // SAFETY: frame is valid.
        let value = unsafe { decode_operand(frame, src_enc) };
        // OTP treats an internal match context as a bitstring. A non-resume
        // start allocates a fresh context at its current cursor.
        if let Some(ctx) = value.as_match_context() {
            // SAFETY: frame is valid.
            unsafe { write_reg_enc(frame, dst_enc, Term::match_context(ctx.clone())) };
            0
        } else if let Some(ctx) = value.binary_match_context() {
            // Whole binaries and large sub-binaries share their exact byte
            // window; a sub-byte bitstring seeds from its bit view.
            // SAFETY: frame is valid.
            unsafe { write_reg_enc(frame, dst_enc, Term::match_context(ctx)) };
            0
        } else if let Some(bb) = value.as_bit_binary() {
            let ctx = BinaryMatchContext::from_bitstring(bb);
            // SAFETY: frame is valid.
            unsafe { write_reg_enc(frame, dst_enc, Term::match_context(ctx)) };
            0
        } else {
            // Not a bitstring: branch or raise according to the source mode.
            1
        }
    }

    /// `bs_match` -- run the pinned command list against the match context in
    /// `ctx_enc`, advancing it in place (unique) or via a clone (shared).
    /// Mirrors `dispatch::binary::bs_match` -- both drive
    /// `dreamvm_interp::run_bs_match_commands`, the single source of command
    /// semantics.
    ///
    /// `cmds_ptr`/`cmds_len` point at the pinned `[BsMatchCommand]` (kept alive
    /// in `CompiledFunction._pinned_bs_commands`). Returns:
    /// - `0`: matched; context advanced and extracted fields written -> continue.
    /// - `1`: a command mismatched (position rolled back) -> branch to fail.
    /// - `2`: the register did not hold a match context (a bytecode invariant
    ///   violation, unreachable in an admitted region since `bs_match` always
    ///   follows a successful `bs_start_match`); sets `JITFRAME_DEOPT` so the
    ///   codegen routes to the deopt block rather than the fail label.
    pub extern "C" fn shim_bs_match(
        frame: *mut JitFrame,
        _ctx: u64,
        ctx_enc: u64,
        cmds_ptr: u64,
        cmds_len: u64,
    ) -> u64 {
        #[cfg(feature = "test-observability")]
        dreamvm_interp::record_bs_match_observability(
            dreamvm_interp::BsMatchObservabilityEvent::MatchAttempt,
        );

        // SAFETY: cmds_ptr/cmds_len describe the pinned command slice produced by
        // `State::pin_bs_commands`, kept alive for the compiled code's lifetime.
        let commands: &[BsMatchCommand] = unsafe {
            std::slice::from_raw_parts(cmds_ptr as *const BsMatchCommand, cmds_len as usize)
        };

        // Fast path: advance a uniquely-owned context IN PLACE (no clone/re-box).
        // The `&mut` slot borrow is confined to this block; the writes are
        // applied after it ends so the frame pointer can be re-used safely.
        let in_place = {
            // SAFETY: frame is valid; the borrow does not escape this block.
            match unsafe { reg_slot_mut(frame, ctx_enc) } {
                Some(slot) => slot.match_context_mut_unique().map(|mctx| {
                    #[cfg(feature = "test-observability")]
                    dreamvm_interp::record_bs_match_observability(
                        dreamvm_interp::BsMatchObservabilityEvent::UniqueProjection,
                    );
                    dreamvm_interp::run_bs_match_commands(mctx, commands)
                }),
                None => None,
            }
        };
        if let Some(result) = in_place {
            match result {
                Ok(Some(writes)) => {
                    // SAFETY: frame is valid; the slot borrow ended above.
                    unsafe { apply_bs_writes(frame, writes) };
                    return 0;
                }
                Ok(None) => return 1,
                Err(_) => {
                    // SAFETY: frame is valid.
                    unsafe { (*frame).status = JITFRAME_DEOPT };
                    return 2;
                }
            }
        }

        // Slow path: the context is shared (a register copy bumped the box) or the
        // slot is not a boxed context. Run the commands against a CLONE and commit
        // the advanced context + extracted values back only on full success.
        // SAFETY: frame is valid.
        let value = unsafe { decode_operand(frame, ctx_enc) };
        let mut working = match value.as_match_context() {
            Some(c) => {
                #[cfg(feature = "test-observability")]
                dreamvm_interp::record_bs_match_observability(
                    dreamvm_interp::BsMatchObservabilityEvent::SharedFallback,
                );
                c.clone()
            }
            None => {
                // SAFETY: frame is valid.
                unsafe { (*frame).status = JITFRAME_DEOPT };
                return 2;
            }
        };
        match dreamvm_interp::run_bs_match_commands(&mut working, commands) {
            Ok(Some(writes)) => {
                // SAFETY: frame is valid.
                unsafe {
                    write_reg_enc(frame, ctx_enc, Term::match_context(working));
                    apply_bs_writes(frame, writes);
                }
                0
            }
            Ok(None) => 1,
            Err(_) => {
                // SAFETY: frame is valid.
                unsafe { (*frame).status = JITFRAME_DEOPT };
                2
            }
        }
    }

    /// `bs_get_binary2 {fail, ms, size, size_all, unit, dst}` -- the standalone
    /// (register-sized or all-remaining) sub-binary extract. Mirrors
    /// `dispatch::binary::get_binary2`: resolve the bit-count, advance the
    /// context in `ms`, and commit (write the advanced context back to `ms` and
    /// the extracted binary to `dst`) only on a successful read.
    ///
    /// `packed` carries the destination register encoding in bits `[0..10]` +
    /// bit 62 (the Y flag; `dst` is always a register, so bit 63 is clear),
    /// `unit` in bits `[32..48]`, and `size_all` in bit 48. Returns:
    /// - `0`: extracted; context advanced + `dst` written -> continue.
    /// - `1`: a length shortfall or an invalid match-side field size -> branch
    ///   to fail.
    /// - `2`: the register held no match context -> deopt (`JITFRAME_DEOPT`).
    pub extern "C" fn shim_bs_get_binary2(
        frame: *mut JitFrame,
        _ctx: u64,
        ms_enc: u64,
        size_enc: u64,
        packed: u64,
    ) -> u64 {
        let dst_enc = packed & (Y_REG_FLAG | 0x3FF);
        let unit = ((packed >> 32) & 0xFFFF) as u32;
        let size_all = (packed >> 48) & 1 != 0;

        // Resolve the requested bit-count up front so a bad size operand fails
        // before any context mutation.
        let num_bits: Option<usize> = if size_all {
            None
        } else {
            // SAFETY: frame is valid.
            let value = unsafe { decode_operand(frame, size_enc) };
            match dreamvm_interp::match_field_size_bits(&value, unit) {
                Some(bits) => Some(bits),
                None => return 1,
            }
        };

        // Advance the context clone; a successful read commits it back to `ms`
        // (as the interpreter does). The write-back overwrites `ms`, so the
        // in-place advance of a possibly Arc-shared clone is benign here.
        // SAFETY: frame is valid.
        let mut ctx_term = unsafe { decode_operand(frame, ms_enc) };
        let ctx = match ctx_term.as_match_context_mut() {
            Some(c) => c,
            None => {
                // SAFETY: frame is valid.
                unsafe { (*frame).status = JITFRAME_DEOPT };
                return 2;
            }
        };
        let result = match num_bits {
            Some(bits) => ctx.get_binary(bits),
            None => {
                // i_bs_get_binary_all2: the remaining length must be a multiple
                // of unit; otherwise branch to fail.
                if unit > 1 && !ctx.bits_remaining().is_multiple_of(unit as usize) {
                    return 1;
                }
                ctx.get_tail()
            }
        };
        match result {
            Ok(term) => {
                // SAFETY: frame is valid.
                unsafe {
                    write_reg_enc(frame, ms_enc, ctx_term);
                    write_reg_enc(frame, dst_enc, term);
                }
                0
            }
            // NotEnoughBits is the only real failure; get_binary/get_tail never
            // return a UTF-8 or float-only error.
            Err(_) => 1,
        }
    }

    /// `put_map_assoc {fail, src, dst, [(key, val)]}` -- build a new map from
    /// `src` with each `(key, val)` inserted/updated. JIT handles ONLY the small
    /// `Map` rep (validated binary fast path + bounded exact fallback, preserving
    /// existing entry order); for the `HamtMap` rep (which needs the C1.6 off-heap insert
    /// discipline) and for a non-map src (badmap/fail), returns 1 to DEOPT -- the
    /// interpreter handles those, and `put_map_assoc` is pure so the re-run is
    /// sound. The pairs are pinned FLAT (`[key_enc, val_enc, ...]`). Mirrors
    /// `dispatch::maps::put_map_assoc`'s small-`Map` arm exactly.
    pub extern "C" fn shim_put_map_assoc(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        pairs_ptr: u64,
        packed: u64,
    ) -> u64 {
        let count = (packed >> 32) as usize;
        let dst_idx = (packed & 0xffff_ffff) as usize;
        let m = unsafe { decode_operand(frame, src_enc) };
        match m.view() {
            ReprView::Map(sm) => {
                #[cfg(feature = "test-observability")]
                let observation = begin_map_update_observation(
                    MapUpdateBackend::Native,
                    MapUpdateOperation::Assoc,
                    MapUpdateSource::Flat,
                    sm.as_slice().len(),
                    count,
                );
                let mut merged: Vec<(Term, Term)> = sm.as_slice().to_vec();
                #[cfg(feature = "test-observability")]
                observation.record_logical_source_entry_clones(sm.as_slice().len());
                let pairs: &[u64] =
                    unsafe { std::slice::from_raw_parts(pairs_ptr as *const u64, count * 2) };
                for i in 0..count {
                    let k = unsafe { decode_operand(frame, pairs[2 * i]) };
                    let v = unsafe { decode_operand(frame, pairs[2 * i + 1]) };
                    let binary = merged.binary_search_by(|(candidate, _)| candidate.cmp(&k));
                    let found = binary
                        .ok()
                        .filter(|&index| merged[index].0 == k)
                        .or_else(|| merged.iter().position(|(candidate, _)| candidate == &k));
                    match found {
                        Some(index) => merged[index].1 = v,
                        None => {
                            let index = merged
                                .iter()
                                .position(|(candidate, _)| candidate > &k)
                                .unwrap_or(merged.len());
                            merged.insert(index, (k, v));
                        }
                    }
                }
                #[cfg(feature = "test-observability")]
                observation.record_output_builder(
                    usize::from(merged.capacity() != 0),
                    merged
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(Term, Term)>()),
                );
                let new_map = Term::map_from_preserved_pairs(merged);
                unsafe { x_write(frame, dst_idx, new_map) };
                #[cfg(feature = "test-observability")]
                observation.complete();
                0
            }
            #[cfg(feature = "test-observability")]
            ReprView::HamtMap(hamt) => {
                begin_map_update_observation(
                    MapUpdateBackend::Native,
                    MapUpdateOperation::Assoc,
                    MapUpdateSource::Hamt,
                    hamt.len(),
                    count,
                )
                .deoptimize();
                1
            }
            #[cfg(feature = "test-observability")]
            _ => {
                begin_map_update_observation(
                    MapUpdateBackend::Native,
                    MapUpdateOperation::Assoc,
                    MapUpdateSource::NonMap,
                    0,
                    count,
                )
                .deoptimize();
                1
            }
            #[cfg(not(feature = "test-observability"))]
            _ => 1,
        }
    }

    /// `put_map_exact {fail, src, dst, [(key, val)]}` -- like `put_map_assoc` but
    /// EVERY key must already exist in `src` (else fail). JIT handles ONLY the
    /// small `Map` rep: all-or-nothing exact key validation, then update in
    /// place without changing stored order. Returns 1 to DEOPT for `HamtMap` / non-map /
    /// a missing key (the interpreter handles the off-heap update + the
    /// fail/badkey path; pure, so the re-run is sound). Mirrors the small-`Map`
    /// arm of `dispatch::maps::put_map_exact`.
    pub extern "C" fn shim_put_map_exact(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        pairs_ptr: u64,
        packed: u64,
    ) -> u64 {
        let count = (packed >> 32) as usize;
        let dst_idx = (packed & 0xffff_ffff) as usize;
        let m = unsafe { decode_operand(frame, src_enc) };
        match m.view() {
            ReprView::Map(sm) => {
                #[cfg(feature = "test-observability")]
                let observation = begin_map_update_observation(
                    MapUpdateBackend::Native,
                    MapUpdateOperation::Exact,
                    MapUpdateSource::Flat,
                    sm.as_slice().len(),
                    count,
                );
                let mut merged: Vec<(Term, Term)> = sm.as_slice().to_vec();
                #[cfg(feature = "test-observability")]
                observation.record_output_builder(
                    usize::from(merged.capacity() != 0),
                    merged
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(Term, Term)>()),
                );
                #[cfg(feature = "test-observability")]
                observation.record_logical_source_entry_clones(sm.as_slice().len());
                let pairs: &[u64] =
                    unsafe { std::slice::from_raw_parts(pairs_ptr as *const u64, count * 2) };
                for i in 0..count {
                    let k = unsafe { decode_operand(frame, pairs[2 * i]) };
                    let v = unsafe { decode_operand(frame, pairs[2 * i + 1]) };
                    let binary = merged.binary_search_by(|(candidate, _)| candidate.cmp(&k));
                    let found = binary
                        .ok()
                        .filter(|&index| merged[index].0 == k)
                        .or_else(|| merged.iter().position(|(candidate, _)| candidate == &k));
                    match found {
                        Some(index) => merged[index].1 = v,
                        None => {
                            #[cfg(feature = "test-observability")]
                            observation.deoptimize();
                            return 1;
                        }
                    }
                }
                let new_map = Term::map_from_preserved_pairs(merged);
                unsafe { x_write(frame, dst_idx, new_map) };
                #[cfg(feature = "test-observability")]
                observation.complete();
                0
            }
            #[cfg(feature = "test-observability")]
            ReprView::HamtMap(hamt) => {
                begin_map_update_observation(
                    MapUpdateBackend::Native,
                    MapUpdateOperation::Exact,
                    MapUpdateSource::Hamt,
                    hamt.len(),
                    count,
                )
                .deoptimize();
                1
            }
            #[cfg(feature = "test-observability")]
            _ => {
                begin_map_update_observation(
                    MapUpdateBackend::Native,
                    MapUpdateOperation::Exact,
                    MapUpdateSource::NonMap,
                    0,
                    count,
                )
                .deoptimize();
                1
            }
            #[cfg(not(feature = "test-observability"))]
            _ => 1,
        }
    }

    /// `is_tagged_tuple {fail, src, arity, tag}` -- returns 1 if `src` is a tuple
    /// of EXACTLY `arity` elements whose first element is the atom `tag`. Mirrors
    /// `guards::is_tagged_tuple`. View-only (reads the arity + element 0, no
    /// allocation). The `tag` atom rides the standard operand encoding (a pinned
    /// literal `Term`), decoded here and compared to `elems[0]` by `Term`
    /// equality (atom identity).
    pub extern "C" fn shim_is_tagged_tuple(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        arity: u64,
        tag_enc: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        let tag = unsafe { decode_operand(frame, tag_enc) };
        let passed = matches!(
            v.view(),
            ReprView::Tuple(elems)
                if elems.len() as u64 == arity
                    && elems.first().map(|e| *e == tag).unwrap_or(false)
        );
        u64::from(passed)
    }

    /// `get_map_elements {fail, src, [(key, dst)]}` -- ALL-OR-NOTHING multi-key
    /// map read. If `src` is a map and EVERY key is present, write each value to
    /// its `dst` and return 0 (continue); on ANY missing key, or a non-map src,
    /// write nothing and return 1 (the codegen branches to fail). Mirrors
    /// `dispatch::maps::get_map_elements`, replicating BOTH the small-`Map`
    /// binary-search and the `HamtMap` direct lookup. View-only (no allocation
    /// -> no GC safepoint). The pairs are pinned FLAT: `[key_enc, dst_idx, ...]`,
    /// two `u64` per pair, `count` pairs.
    pub extern "C" fn shim_get_map_elements(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        pairs_ptr: u64,
        count: u64,
    ) -> u64 {
        let count = count as usize;
        let m = unsafe { decode_operand(frame, src_enc) };
        // SAFETY: pairs_ptr was produced by `state.pin_encodings`, which keeps the
        // flat `Vec<u64>` alive in `CompiledFunction._pinned_encodings`.
        let pairs: &[u64] =
            unsafe { std::slice::from_raw_parts(pairs_ptr as *const u64, count * 2) };
        // Resolve all values first (all-or-nothing); no writes until all found.
        // Inline-backed, matching the interpreter's `get_map_elements_commit`:
        // a narrow match (the common case) resolves with no heap traffic at
        // all, and only a rare wide (>8-key) match spills.
        let mut resolved: SmallVec<[Term; 8]> = SmallVec::with_capacity(count);
        match m.view() {
            ReprView::Map(sm) => {
                let entries = sm.as_slice();
                for i in 0..count {
                    let key = unsafe { decode_operand(frame, pairs[2 * i]) };
                    let binary = entries.binary_search_by(|(candidate, _)| candidate.cmp(&key));
                    let found = binary
                        .ok()
                        .filter(|&index| entries[index].0 == key)
                        .or_else(|| entries.iter().position(|(candidate, _)| candidate == &key));
                    match found {
                        Some(index) => resolved.push(entries[index].1.clone()),
                        None => return 1, // missing key -> fail (no writes)
                    }
                }
            }
            ReprView::HamtMap(hamt) => {
                for i in 0..count {
                    let key = unsafe { decode_operand(frame, pairs[2 * i]) };
                    match hamt.get(&key) {
                        Some(val) => resolved.push(val.clone()),
                        None => return 1,
                    }
                }
            }
            _ => return 1, // not a map -> fail
        }
        // All keys found: write each resolved value to its dst register.
        for (i, val) in resolved.into_iter().enumerate() {
            let dst_idx = pairs[2 * i + 1] as usize;
            unsafe { x_write(frame, dst_idx, val) };
        }
        0
    }

    /// `has_map_fields {fail, src, [key]}` -- returns 1 if `src` is a map
    /// containing EVERY key, else 0 (the codegen branches to fail). View-only (no
    /// writes, no allocation). Mirrors `dispatch::maps::has_map_fields` across
    /// both reps. The keys are pinned as a `&[u64]` slice (one encoding per key).
    pub extern "C" fn shim_has_map_fields(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        keys_ptr: u64,
        count: u64,
    ) -> u64 {
        let count = count as usize;
        let m = unsafe { decode_operand(frame, src_enc) };
        let keys: &[u64] = unsafe { std::slice::from_raw_parts(keys_ptr as *const u64, count) };
        let all_present = match m.view() {
            ReprView::Map(sm) => {
                let entries = sm.as_slice();
                keys.iter().all(|&k_enc| {
                    let key = unsafe { decode_operand(frame, k_enc) };
                    let binary = entries.binary_search_by(|(candidate, _)| candidate.cmp(&key));
                    binary
                        .ok()
                        .filter(|&index| entries[index].0 == key)
                        .or_else(|| entries.iter().position(|(candidate, _)| candidate == &key))
                        .is_some()
                })
            }
            ReprView::HamtMap(hamt) => keys.iter().all(|&k_enc| {
                let key = unsafe { decode_operand(frame, k_enc) };
                hamt.get(&key).is_some()
            }),
            _ => false, // not a map -> fail
        };
        u64::from(all_present)
    }

    // -----------------------------------------------------------------------
    // Shim: native-record read / type-test opcodes (OTP 29 typed records)
    //
    // Each shim reads the record instance through the SAME `dreamvm-term`
    // accessors the interpreter's `op_is_*` / `op_get_record_*` use
    // (`Term::is_native_record` / `Term::as_native_record` / `NativeRecord::field`),
    // so JIT == interp is the oracle -- no repr layout is reimplemented here.
    // All are PURE / view-only: they read the record and write destination
    // X-registers only on clean success (no allocation -> no GC safepoint).
    // `put_record` (opcode 189) CONSTRUCTS a record (allocates) and is NOT
    // lowered -- a function containing it stays on the interpreter deopt path.
    // -----------------------------------------------------------------------

    /// `is_any_native_record {fail, src}` (opcode 186) -- returns 1 if `src` is a
    /// native record, else 0 (the codegen branches to fail). Mirrors
    /// `op_is_any_native_record` (`Term::is_native_record`).
    pub extern "C" fn shim_is_any_native_record(
        frame: *mut JitFrame,
        _ctx: u64,
        src_enc: u64,
        _unused1: u64,
        _unused2: u64,
    ) -> u64 {
        let v = unsafe { decode_operand(frame, src_enc) };
        u64::from(v.is_native_record())
    }

    /// `is_native_record {fail, rec, module, name}` (opcode 187) -- returns 1 if
    /// `rec` is a native record whose defining module and name equal the
    /// `module` / `name` atom literals, else 0 (branch to fail). Mirrors
    /// `op_is_native_record`. The module/name operands are compile-time atom
    /// literals; a non-atom there is malformed bytecode (the interpreter's
    /// `operand_atom` would raise `badrecord`) and is treated as a non-match (0)
    /// here -- unreachable for loader-validated bytecode, same convention as
    /// `shim_is_function2`'s non-`Int` arity.
    pub extern "C" fn shim_is_native_record(
        frame: *mut JitFrame,
        _ctx: u64,
        rec_enc: u64,
        module_enc: u64,
        name_enc: u64,
    ) -> u64 {
        let rec = unsafe { decode_operand(frame, rec_enc) };
        let want_module = unsafe { decode_operand(frame, module_enc) };
        let want_name = unsafe { decode_operand(frame, name_enc) };
        let is_match = match (
            rec.as_native_record(),
            want_module.as_atom(),
            want_name.as_atom(),
        ) {
            (Some(r), Some(m), Some(n)) => r.module == *m && r.name == *n,
            _ => false,
        };
        u64::from(is_match)
    }

    /// `get_record_elements {fail, rec, [(field, dst)]}` (opcode 188) --
    /// ALL-OR-NOTHING multi-field native-record read. If `rec` is a native
    /// record and EVERY field is present, write each value to its dst X-register
    /// and return 0 (continue); on a non-record or ANY missing field, write
    /// nothing and return 1 (the codegen branches to fail). Mirrors
    /// `op_get_record_elements` (`NativeRecord::field`), including the
    /// resolve-all-before-writing all-or-nothing discipline. Pairs pinned FLAT:
    /// `[field_enc, dst_idx, ...]`, two `u64` per pair, `count` pairs.
    pub extern "C" fn shim_get_record_elements(
        frame: *mut JitFrame,
        _ctx: u64,
        rec_enc: u64,
        pairs_ptr: u64,
        count: u64,
    ) -> u64 {
        let count = count as usize;
        let rec = unsafe { decode_operand(frame, rec_enc) };
        let Some(record) = rec.as_native_record() else {
            return 1; // not a record -> fail (no writes)
        };
        // SAFETY: pairs_ptr was produced by `state.pin_encodings`, which keeps the
        // flat `Vec<u64>` alive in `CompiledFunction._pinned_encodings`.
        let pairs: &[u64] =
            unsafe { std::slice::from_raw_parts(pairs_ptr as *const u64, count * 2) };
        // Resolve all fields first (all-or-nothing); no writes until all found.
        // Inline-backed for the same reason as `shim_get_map_elements`.
        let mut resolved: SmallVec<[Term; 8]> = SmallVec::with_capacity(count);
        for i in 0..count {
            let field = unsafe { decode_operand(frame, pairs[2 * i]) };
            match field.as_atom().and_then(|a| record.field(a)) {
                Some(v) => resolved.push(v.clone()),
                None => return 1, // missing field (or non-atom) -> fail (no writes)
            }
        }
        for (i, val) in resolved.into_iter().enumerate() {
            let dst_idx = pairs[2 * i + 1] as usize;
            unsafe { x_write(frame, dst_idx, val) };
        }
        0
    }

    /// `is_record_accessible {fail, rec, scope}` (opcode 190) -- returns 1 if
    /// `rec` is a native record accessible in the given `scope`, else 0 (branch
    /// to fail). For `scope == external`, accessible iff the record is exported;
    /// for a wildcard scope (any other atom -- the executing module name),
    /// accessible iff exported OR defined in the current module. Mirrors
    /// `op_is_record_accessible`; the current-module name comes from
    /// `JitFrame.module` (the exact activated execution owner), projected to
    /// the same portable module and activated name the interpreter reads.
    pub extern "C" fn shim_is_record_accessible(
        frame: *mut JitFrame,
        _code_ctx: u64,
        rec_enc: u64,
        scope_enc: u64,
        _unused: u64,
    ) -> u64 {
        let rec = unsafe { decode_operand(frame, rec_enc) };
        let scope = unsafe { decode_operand(frame, scope_enc) };
        let Some(record) = rec.as_native_record() else {
            return 0; // not a record -> fail
        };
        let external = scope
            .as_atom()
            .is_some_and(|a| a.atom().as_str() == "external");
        let accessible = if external {
            record.is_exported
        } else {
            // Wildcard (`auto_local`): accessible if exported OR defined in the
            // SAFETY: frame.module points to the executing activated owner for
            // the whole native call.
            let activation = unsafe { &*(*frame).module };
            record.is_exported
                || activation
                    .atom(activation.module().name)
                    .is_some_and(|module| record.module == *module)
        };
        u64::from(accessible)
    }

    /// `get_record_field {fail, rec, id, field, dst}` (opcode 191) --
    /// single-field native-record read. On CLEAN SUCCESS (rec is a native
    /// record, the `id` identity matches, and the `field` is present) write the
    /// value to `dst` and return 0 (continue). On ANY failure (non-record, id
    /// mismatch, or missing field) return 1 to DEOPT: the interpreter re-runs
    /// the function and reproduces the exact fail-branch-or-raise behaviour of
    /// `op_get_record_field` (`error:{badrecord,_}` / `error:{badfield,_}`, or a
    /// branch to `fail` in guard context). Pure up to the single success write,
    /// so the whole-region re-run is sound -- the same deopt-on-failure
    /// discipline as `shim_get_tuple_element`. `id`/`field` are pinned FLAT as
    /// `[id_enc, field_enc]`; `dst` is the X-register index.
    pub extern "C" fn shim_get_record_field(
        frame: *mut JitFrame,
        _ctx: u64,
        rec_enc: u64,
        id_field_ptr: u64,
        dst_idx: u64,
    ) -> u64 {
        let rec = unsafe { decode_operand(frame, rec_enc) };
        let Some(record) = rec.as_native_record() else {
            return 1; // not a record -> deopt (interp raises/branches)
        };
        // SAFETY: id_field_ptr is a pinned `[id_enc, field_enc]` slice kept alive
        // in `CompiledFunction._pinned_encodings`.
        let idf: &[u64] = unsafe { std::slice::from_raw_parts(id_field_ptr as *const u64, 2) };
        let id_term = unsafe { decode_operand(frame, idf[0]) };
        let field = unsafe { decode_operand(frame, idf[1]) };

        // Identity check, mirroring `op_get_record_field`: a local atom id (name
        // match or the `'_'` wildcard), or an external `{Module, Name}` id
        // (module+name match AND the record exported).
        let id_ok = match id_term.view() {
            ReprView::Atom(a) => a.atom().as_str() == "_" || *a == record.name,
            ReprView::NativeRecord(_) | ReprView::Nil => false,
            _ => match id_term.as_tuple() {
                Some(pair) if pair.len() == 2 => {
                    let mod_ok = pair[0].as_atom().is_some_and(|m| *m == record.module);
                    let name_ok = pair[1].as_atom().is_some_and(|n| *n == record.name);
                    mod_ok && name_ok && record.is_exported
                }
                _ => false,
            },
        };
        if !id_ok {
            return 1; // id mismatch -> deopt (interp raises badrecord / branches)
        }
        match field.as_atom().and_then(|a| record.field(a)) {
            Some(v) => {
                let value = v.clone();
                unsafe { x_write(frame, dst_idx as usize, value) };
                0
            }
            None => 1, // missing field -> deopt (interp raises badfield / branches)
        }
    }

    /// `put_record {fail, id, src, dst, updates}` (opcode 189) -- CONSTRUCT a
    /// native record and write it to `dst`. This is the ONLY allocating
    /// native-record opcode: `Term::native_record` bumps the SAME slot-collected
    /// arena as `shim_put_tuple` / `shim_put_list` (`Term::from_boxed`), so it is
    /// GC-safe for the identical reason -- DREAM's collector runs only at
    /// slot boundaries, never mid-instruction, and a JIT leaf returns before the
    /// next boundary, so the freshly-boxed record is a normal root the next slot.
    ///
    /// Construction reuses the interpreter's OWN core (`build_created_record` /
    /// `build_updated_record` in `dreamvm-interp`); no record layout is
    /// re-implemented here. The shim handles the cases resolvable from the
    /// executing module and DEOPTS (returns 1, NO write) on anything the
    /// interpreter re-run must own or raise:
    ///   - CREATE (`src == nil`) with a foreign external id (a different module):
    ///     needs the process module table -> deopt.
    ///   - CREATE with an unknown / external-not-exported definition, a malformed
    ///     id, or a non-atom update field: -> deopt (interp raises `badrecord`).
    ///   - Any `badfield` / `novalue`: -> deopt (interp raises with the fvalue).
    ///   - UPDATE (`src` not nil) with a non-record src: -> deopt (`badrecord`).
    ///
    /// Pure up to the single success write, so the whole-region re-run reproduces
    /// the exact result/exception -- same deopt-on-failure discipline as
    /// `shim_get_record_field`.
    ///
    /// `updates_ptr` -> flat `[field_enc, val_enc, ...]` (`count` pairs);
    /// `packed = (count << 32) | dst_idx`; `idsrc_ptr` -> `[id_enc, src_enc]`.
    pub extern "C" fn shim_put_record(
        frame: *mut JitFrame,
        _code_ctx: u64,
        updates_ptr: u64,
        packed: u64,
        idsrc_ptr: u64,
    ) -> u64 {
        use dreamvm_interp::RecordBuild;

        let count = (packed >> 32) as usize;
        let dst_idx = (packed & 0xffff_ffff) as usize;

        // SAFETY: idsrc_ptr is a pinned `[id_enc, src_enc]` slice kept alive in
        // `CompiledFunction._pinned_encodings`.
        let idsrc: &[u64] = unsafe { std::slice::from_raw_parts(idsrc_ptr as *const u64, 2) };
        let id_term = unsafe { decode_operand(frame, idsrc[0]) };
        let src_term = unsafe { decode_operand(frame, idsrc[1]) };

        #[cfg(feature = "term-heap-kernel-migration")]
        if src_term.is_nil() {
            // Fresh creation belongs to the interpreter's atomic resident
            // transaction. Deopt before decoding fields or writing `dst`.
            return 1;
        }

        // Decode the update list into (field_atom, value) pairs, mirroring the
        // interpreter's `operand_atom` + `eval_operand`. A non-atom field -> deopt
        // (the interpreter re-run raises `badrecord`).
        // Inline-backed: a record update names a handful of fields, so the
        // decode costs no heap traffic. `build_created_record` /
        // `build_updated_record` take a slice, which `SmallVec` derefs to.
        let mut supplied: SmallVec<[(dreamvm_term::AtomIndex, Term); 8]> =
            SmallVec::with_capacity(count);
        if count != 0 {
            // SAFETY: updates_ptr is a pinned flat `[field_enc, val_enc, ...]`
            // slice (2*count u64) kept alive in `_pinned_encodings`.
            let ups: &[u64] =
                unsafe { std::slice::from_raw_parts(updates_ptr as *const u64, count * 2) };
            for i in 0..count {
                let field = unsafe { decode_operand(frame, ups[2 * i]) };
                let value = unsafe { decode_operand(frame, ups[2 * i + 1]) };
                let Some(field_atom) = field.as_atom().cloned() else {
                    return 1; // non-atom field -> deopt (interp raises badrecord)
                };
                supplied.push((field_atom, value));
            }
        }

        let build = if src_term.is_nil() {
            #[cfg(feature = "term-heap-kernel-migration")]
            unreachable!("resident fresh record creation deopts before field decoding");
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                // CREATE path. The record definition and executing module name
                // come through the exact activated owner in `JitFrame`, as in
                // `shim_is_record_accessible`.
                // SAFETY: frame.module points to the executing activated owner for
                // the whole native call.
                let activation = unsafe { &*(*frame).module };
                let module = activation.module();
                let Some(execution_module) = activation.atom(module.name) else {
                    return 1;
                };
                let Some((rec_module, rec_name, is_external)) =
                    dreamvm_interp::classify_record_id(&id_term, execution_module)
                else {
                    return 1; // malformed id -> deopt (interp raises badrecord)
                };
                if is_external && rec_module != *execution_module {
                    // Foreign-module definition resolution needs the process module
                    // table, which the shim does not have -> deopt to the interpreter.
                    return 1;
                }
                let Some(def) = module
                    .records
                    .iter()
                    .find(|definition| activation.atom(definition.name) == Some(&rec_name))
                else {
                    return 1; // unknown record -> deopt (interp raises badrecord)
                };
                if is_external && !def.is_exported {
                    return 1; // external create of a non-exported record -> deopt
                }
                dreamvm_interp::build_created_record(
                    &rec_module,
                    &rec_name,
                    def,
                    &supplied,
                    activation,
                )
            }
        } else {
            // UPDATE path: the source instance is self-describing (no registry).
            let Some(record) = src_term.as_native_record() else {
                return 1; // non-record src -> deopt (interp raises badrecord)
            };
            dreamvm_interp::build_updated_record(record, &supplied)
        };

        match build {
            RecordBuild::Ok(record) => {
                // Allocate into the slot-collected arena (like put_tuple) and store.
                unsafe { x_write(frame, dst_idx, Term::native_record(record)) };
                0
            }
            // badfield / novalue -> deopt; the interpreter re-runs and raises with
            // the exact `{{Module,Name},Field}` fvalue payload. No write happened.
            RecordBuild::Badfield(_) | RecordBuild::Novalue(_) | RecordBuild::ResidentDefault => 1,
        }
    }

    // -----------------------------------------------------------------------
    // Exception helpers
    // -----------------------------------------------------------------------

    /// Take the `Exception` stored in `frame.exception_ptr`, returning ownership.
    ///
    /// Returns `None` if the pointer is null.
    ///
    /// # Safety
    ///
    /// `frame` must be valid. `exception_ptr` must be either null or a valid
    /// pointer produced by `Box::into_raw(Box::new(Exception))`.
    pub unsafe fn take_frame_exception(frame: *mut JitFrame) -> Option<dreamvm_error::Exception> {
        use std::ptr;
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

    // -----------------------------------------------------------------------
    // Re-exports for the parent module
    // -----------------------------------------------------------------------

    pub use shim_allocate as shim_allocate_impl;
    pub use shim_append_call_ext as shim_append_call_ext_impl;
    pub use shim_append_nil_rhs_cached_x as shim_append_nil_rhs_cached_x_impl;
    pub use shim_append_nil_rhs_x as shim_append_nil_rhs_x_impl;
    pub use shim_bif1 as shim_bif1_impl;
    pub use shim_bif2 as shim_bif2_impl;
    pub use shim_bs_get_binary2 as shim_bs_get_binary2_impl;
    pub use shim_bs_match as shim_bs_match_impl;
    pub use shim_bs_start_match as shim_bs_start_match_impl;
    pub use shim_counters_add_call_ext as shim_counters_add_call_ext_impl;
    pub use shim_deallocate as shim_deallocate_impl;
    pub use shim_filter_rem_ne_zero as shim_filter_rem_ne_zero_impl;
    pub use shim_get_hd as shim_get_hd_impl;
    pub use shim_get_list as shim_get_list_impl;
    pub use shim_get_map_elements as shim_get_map_elements_impl;
    pub use shim_get_record_elements as shim_get_record_elements_impl;
    pub use shim_get_record_field as shim_get_record_field_impl;
    pub use shim_get_tl as shim_get_tl_impl;
    pub use shim_get_tuple_element as shim_get_tuple_element_impl;
    pub use shim_has_map_fields as shim_has_map_fields_impl;
    pub use shim_heap_need as shim_heap_need_impl;
    pub use shim_is_any_native_record as shim_is_any_native_record_impl;
    pub use shim_is_atom as shim_is_atom_impl;
    pub use shim_is_binary as shim_is_binary_impl;
    pub use shim_is_bitstring as shim_is_bitstring_impl;
    pub use shim_is_boolean as shim_is_boolean_impl;
    pub use shim_is_eq_exact as shim_is_eq_exact_impl;
    pub use shim_is_float as shim_is_float_impl;
    pub use shim_is_function as shim_is_function_impl;
    pub use shim_is_function2 as shim_is_function2_impl;
    pub use shim_is_ge as shim_is_ge_impl;
    pub use shim_is_integer as shim_is_integer_impl;
    pub use shim_is_list as shim_is_list_impl;
    pub use shim_is_lt as shim_is_lt_impl;
    pub use shim_is_map as shim_is_map_impl;
    pub use shim_is_native_record as shim_is_native_record_impl;
    pub use shim_is_nil as shim_is_nil_impl;
    pub use shim_is_nonempty_list as shim_is_nonempty_list_impl;
    pub use shim_is_number as shim_is_number_impl;
    pub use shim_is_pid as shim_is_pid_impl;
    pub use shim_is_port as shim_is_port_impl;
    pub use shim_is_record_accessible as shim_is_record_accessible_impl;
    pub use shim_is_reference as shim_is_reference_impl;
    pub use shim_is_tagged_tuple as shim_is_tagged_tuple_impl;
    pub use shim_is_tuple as shim_is_tuple_impl;
    pub use shim_move_lit_x as shim_move_lit_x_impl;
    pub use shim_move_lit_y as shim_move_lit_y_impl;
    pub use shim_move_x_x as shim_move_x_x_impl;
    pub use shim_move_x_y as shim_move_x_y_impl;
    pub use shim_move_y_x as shim_move_y_x_impl;
    pub use shim_process_exit_continue as shim_process_exit_continue_impl;
    pub use shim_process_exit_wait as shim_process_exit_wait_impl;
    pub use shim_process_loop_rec_end as shim_process_loop_rec_end_impl;
    pub use shim_process_loop_rec_peek as shim_process_loop_rec_peek_impl;
    pub use shim_process_remove_message as shim_process_remove_message_impl;
    pub use shim_process_send as shim_process_send_impl;
    pub use shim_process_wait_drain as shim_process_wait_drain_impl;
    pub use shim_put_list as shim_put_list_impl;
    pub use shim_put_map_assoc as shim_put_map_assoc_impl;
    pub use shim_put_map_exact as shim_put_map_exact_impl;
    pub use shim_put_record as shim_put_record_impl;
    pub use shim_put_tuple as shim_put_tuple_impl;
    pub use shim_raw_tail_unwind as shim_raw_tail_unwind_impl;
    pub use shim_select_tuple_arity as shim_select_tuple_arity_impl;
    pub use shim_select_val as shim_select_val_impl;
    pub use shim_spill_frame as shim_spill_frame_impl;
    pub use shim_store_bool as shim_store_bool_impl;
    pub use shim_store_int as shim_store_int_impl;
    pub use shim_test_arity as shim_test_arity_impl;
    pub use shim_typed_current_spill as shim_typed_current_spill_impl;
}

// ---------------------------------------------------------------------------
// Safe stubs (default build without `unsafe-jit`)
//
// These stubs have the same function signatures as the real shims. They are
// addressable (`&shim_move_x_x as *const u8` compiles) so the JIT builder can
// register symbols without unsafe, but they will never be called at runtime:
// `execute_jit` is also gated on `unsafe-jit`, so the JIT'd code is never
// actually invoked in a default build.
//
// Note: taking a function pointer (`fn() -> u64`) as `*const u8` via `as`
// coercion is safe in Rust. Calling through a raw function pointer is what
// requires `unsafe`.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "unsafe-jit"))]
mod shims_safe {
    use crate::frame::JitFrame;

    macro_rules! safe_stub {
        ($name:ident) => {
            #[allow(dead_code)]
            pub extern "C" fn $name(
                _frame: *mut JitFrame,
                _ctx: u64,
                _a0: u64,
                _a1: u64,
                _a2: u64,
            ) -> u64 {
                // Never called in the default build: `execute_jit` is gated on
                // `unsafe-jit` and is the only path that invokes shims via JIT'd
                // code. If somehow reached, return a sentinel that triggers deopt.
                1
            }
        };
    }

    safe_stub!(shim_move_x_x_impl);
    safe_stub!(shim_move_lit_x_impl);
    safe_stub!(shim_move_x_y_impl);
    safe_stub!(shim_move_y_x_impl);
    safe_stub!(shim_move_lit_y_impl);
    safe_stub!(shim_allocate_impl);
    safe_stub!(shim_deallocate_impl);
    safe_stub!(shim_heap_need_impl);
    safe_stub!(shim_append_call_ext_impl);
    safe_stub!(shim_append_nil_rhs_cached_x_impl);
    safe_stub!(shim_append_nil_rhs_x_impl);
    safe_stub!(shim_counters_add_call_ext_impl);
    safe_stub!(shim_bif2_impl);
    safe_stub!(shim_bif1_impl);
    safe_stub!(shim_bs_get_binary2_impl);
    safe_stub!(shim_bs_match_impl);
    safe_stub!(shim_bs_start_match_impl);
    safe_stub!(shim_get_tuple_element_impl);
    safe_stub!(shim_get_hd_impl);
    safe_stub!(shim_get_tl_impl);
    safe_stub!(shim_get_list_impl);
    safe_stub!(shim_filter_rem_ne_zero_impl);
    safe_stub!(shim_get_map_elements_impl);
    safe_stub!(shim_has_map_fields_impl);
    safe_stub!(shim_is_any_native_record_impl);
    safe_stub!(shim_is_native_record_impl);
    safe_stub!(shim_get_record_elements_impl);
    safe_stub!(shim_is_record_accessible_impl);
    safe_stub!(shim_get_record_field_impl);
    safe_stub!(shim_put_list_impl);
    safe_stub!(shim_put_map_assoc_impl);
    safe_stub!(shim_put_map_exact_impl);
    safe_stub!(shim_put_record_impl);
    safe_stub!(shim_put_tuple_impl);
    safe_stub!(shim_is_eq_exact_impl);
    safe_stub!(shim_is_ge_impl);
    safe_stub!(shim_is_lt_impl);
    safe_stub!(shim_is_integer_impl);
    safe_stub!(shim_is_atom_impl);
    safe_stub!(shim_is_pid_impl);
    safe_stub!(shim_is_nil_impl);
    safe_stub!(shim_is_list_impl);
    safe_stub!(shim_is_nonempty_list_impl);
    safe_stub!(shim_is_tuple_impl);
    safe_stub!(shim_is_map_impl);
    safe_stub!(shim_is_float_impl);
    safe_stub!(shim_is_number_impl);
    safe_stub!(shim_is_binary_impl);
    safe_stub!(shim_is_reference_impl);
    safe_stub!(shim_is_port_impl);
    safe_stub!(shim_is_function_impl);
    safe_stub!(shim_is_function2_impl);
    safe_stub!(shim_is_boolean_impl);
    safe_stub!(shim_is_bitstring_impl);
    safe_stub!(shim_test_arity_impl);
    safe_stub!(shim_is_tagged_tuple_impl);
    safe_stub!(shim_select_tuple_arity_impl);
    safe_stub!(shim_select_val_impl);
    safe_stub!(shim_spill_frame_impl);
    safe_stub!(shim_raw_tail_unwind_impl);
    safe_stub!(shim_process_loop_rec_peek_impl);
    safe_stub!(shim_process_loop_rec_end_impl);
    safe_stub!(shim_process_exit_continue_impl);
    safe_stub!(shim_process_exit_wait_impl);
    safe_stub!(shim_process_send_impl);
    safe_stub!(shim_process_remove_message_impl);
    safe_stub!(shim_process_wait_drain_impl);
    safe_stub!(shim_store_bool_impl);
    safe_stub!(shim_store_int_impl);
    safe_stub!(shim_typed_current_spill_impl);
}

// ---------------------------------------------------------------------------
// Public re-exports: pick the real or stub implementation based on the feature.
// ---------------------------------------------------------------------------

#[cfg(feature = "unsafe-jit")]
#[allow(unused_imports)]
pub use shims_impl::{
    shim_allocate_impl as shim_allocate, shim_append_call_ext_impl as shim_append_call_ext,
    shim_append_nil_rhs_cached_x_impl as shim_append_nil_rhs_cached_x,
    shim_append_nil_rhs_x_impl as shim_append_nil_rhs_x, shim_bif1_impl as shim_bif1,
    shim_bif2_impl as shim_bif2, shim_bs_get_binary2_impl as shim_bs_get_binary2,
    shim_bs_match_impl as shim_bs_match, shim_bs_start_match_impl as shim_bs_start_match,
    shim_counters_add_call_ext_impl as shim_counters_add_call_ext,
    shim_deallocate_impl as shim_deallocate,
    shim_filter_rem_ne_zero_impl as shim_filter_rem_ne_zero, shim_get_hd_impl as shim_get_hd,
    shim_get_list_impl as shim_get_list, shim_get_map_elements_impl as shim_get_map_elements,
    shim_get_record_elements_impl as shim_get_record_elements,
    shim_get_record_field_impl as shim_get_record_field, shim_get_tl_impl as shim_get_tl,
    shim_get_tuple_element_impl as shim_get_tuple_element,
    shim_has_map_fields_impl as shim_has_map_fields, shim_heap_need_impl as shim_heap_need,
    shim_is_any_native_record_impl as shim_is_any_native_record, shim_is_atom_impl as shim_is_atom,
    shim_is_binary_impl as shim_is_binary, shim_is_bitstring_impl as shim_is_bitstring,
    shim_is_boolean_impl as shim_is_boolean, shim_is_eq_exact_impl as shim_is_eq_exact,
    shim_is_float_impl as shim_is_float, shim_is_function_impl as shim_is_function,
    shim_is_function2_impl as shim_is_function2, shim_is_ge_impl as shim_is_ge,
    shim_is_integer_impl as shim_is_integer, shim_is_list_impl as shim_is_list,
    shim_is_lt_impl as shim_is_lt, shim_is_map_impl as shim_is_map,
    shim_is_native_record_impl as shim_is_native_record, shim_is_nil_impl as shim_is_nil,
    shim_is_nonempty_list_impl as shim_is_nonempty_list, shim_is_number_impl as shim_is_number,
    shim_is_pid_impl as shim_is_pid, shim_is_port_impl as shim_is_port,
    shim_is_record_accessible_impl as shim_is_record_accessible,
    shim_is_reference_impl as shim_is_reference, shim_is_tagged_tuple_impl as shim_is_tagged_tuple,
    shim_is_tuple_impl as shim_is_tuple, shim_move_lit_x_impl as shim_move_lit_x,
    shim_move_lit_y_impl as shim_move_lit_y, shim_move_x_x_impl as shim_move_x_x,
    shim_move_x_y_impl as shim_move_x_y, shim_move_y_x_impl as shim_move_y_x,
    shim_process_exit_continue_impl as shim_process_exit_continue,
    shim_process_exit_wait_impl as shim_process_exit_wait,
    shim_process_loop_rec_end_impl as shim_process_loop_rec_end,
    shim_process_loop_rec_peek_impl as shim_process_loop_rec_peek,
    shim_process_remove_message_impl as shim_process_remove_message,
    shim_process_send_impl as shim_process_send,
    shim_process_wait_drain_impl as shim_process_wait_drain, shim_put_list_impl as shim_put_list,
    shim_put_map_assoc_impl as shim_put_map_assoc, shim_put_map_exact_impl as shim_put_map_exact,
    shim_put_record_impl as shim_put_record, shim_put_tuple_impl as shim_put_tuple,
    shim_raw_tail_unwind_impl as shim_raw_tail_unwind,
    shim_select_tuple_arity_impl as shim_select_tuple_arity,
    shim_select_val_impl as shim_select_val, shim_spill_frame_impl as shim_spill_frame,
    shim_store_bool_impl as shim_store_bool, shim_store_int_impl as shim_store_int,
    shim_test_arity_impl as shim_test_arity,
    shim_typed_current_spill_impl as shim_typed_current_spill, take_frame_exception,
};

#[cfg(not(feature = "unsafe-jit"))]
#[allow(unused_imports)]
pub use shims_safe::{
    shim_allocate_impl as shim_allocate, shim_append_call_ext_impl as shim_append_call_ext,
    shim_append_nil_rhs_cached_x_impl as shim_append_nil_rhs_cached_x,
    shim_append_nil_rhs_x_impl as shim_append_nil_rhs_x, shim_bif1_impl as shim_bif1,
    shim_bif2_impl as shim_bif2, shim_bs_get_binary2_impl as shim_bs_get_binary2,
    shim_bs_match_impl as shim_bs_match, shim_bs_start_match_impl as shim_bs_start_match,
    shim_counters_add_call_ext_impl as shim_counters_add_call_ext,
    shim_deallocate_impl as shim_deallocate,
    shim_filter_rem_ne_zero_impl as shim_filter_rem_ne_zero, shim_get_hd_impl as shim_get_hd,
    shim_get_list_impl as shim_get_list, shim_get_map_elements_impl as shim_get_map_elements,
    shim_get_record_elements_impl as shim_get_record_elements,
    shim_get_record_field_impl as shim_get_record_field, shim_get_tl_impl as shim_get_tl,
    shim_get_tuple_element_impl as shim_get_tuple_element,
    shim_has_map_fields_impl as shim_has_map_fields, shim_heap_need_impl as shim_heap_need,
    shim_is_any_native_record_impl as shim_is_any_native_record, shim_is_atom_impl as shim_is_atom,
    shim_is_binary_impl as shim_is_binary, shim_is_bitstring_impl as shim_is_bitstring,
    shim_is_boolean_impl as shim_is_boolean, shim_is_eq_exact_impl as shim_is_eq_exact,
    shim_is_float_impl as shim_is_float, shim_is_function_impl as shim_is_function,
    shim_is_function2_impl as shim_is_function2, shim_is_ge_impl as shim_is_ge,
    shim_is_integer_impl as shim_is_integer, shim_is_list_impl as shim_is_list,
    shim_is_lt_impl as shim_is_lt, shim_is_map_impl as shim_is_map,
    shim_is_native_record_impl as shim_is_native_record, shim_is_nil_impl as shim_is_nil,
    shim_is_nonempty_list_impl as shim_is_nonempty_list, shim_is_number_impl as shim_is_number,
    shim_is_pid_impl as shim_is_pid, shim_is_port_impl as shim_is_port,
    shim_is_record_accessible_impl as shim_is_record_accessible,
    shim_is_reference_impl as shim_is_reference, shim_is_tagged_tuple_impl as shim_is_tagged_tuple,
    shim_is_tuple_impl as shim_is_tuple, shim_move_lit_x_impl as shim_move_lit_x,
    shim_move_lit_y_impl as shim_move_lit_y, shim_move_x_x_impl as shim_move_x_x,
    shim_move_x_y_impl as shim_move_x_y, shim_move_y_x_impl as shim_move_y_x,
    shim_process_exit_continue_impl as shim_process_exit_continue,
    shim_process_exit_wait_impl as shim_process_exit_wait,
    shim_process_loop_rec_end_impl as shim_process_loop_rec_end,
    shim_process_loop_rec_peek_impl as shim_process_loop_rec_peek,
    shim_process_remove_message_impl as shim_process_remove_message,
    shim_process_send_impl as shim_process_send,
    shim_process_wait_drain_impl as shim_process_wait_drain, shim_put_list_impl as shim_put_list,
    shim_put_map_assoc_impl as shim_put_map_assoc, shim_put_map_exact_impl as shim_put_map_exact,
    shim_put_record_impl as shim_put_record, shim_put_tuple_impl as shim_put_tuple,
    shim_raw_tail_unwind_impl as shim_raw_tail_unwind,
    shim_select_tuple_arity_impl as shim_select_tuple_arity,
    shim_select_val_impl as shim_select_val, shim_spill_frame_impl as shim_spill_frame,
    shim_store_bool_impl as shim_store_bool, shim_store_int_impl as shim_store_int,
    shim_test_arity_impl as shim_test_arity,
    shim_typed_current_spill_impl as shim_typed_current_spill,
};

/// Process-lifetime helper implementations in stable catalog order.
///
/// The `OnceLock` makes the process-local address projection explicit: the
/// table is built once from the selected real-or-stub functions and then
/// borrowed by every runtime context for the rest of the process. Binding
/// construction validates the complete table before publishing a context.
pub(crate) fn runtime_helper_bindings() -> &'static [dreamvm_native_code::RuntimeHelperBinding] {
    use std::sync::OnceLock;

    use dreamvm_native_code::{NativeHelper, RuntimeHelperBinding};

    static TABLE: OnceLock<Box<[RuntimeHelperBinding]>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let entries: Box<[RuntimeHelperBinding]> = NativeHelper::ALL
                .into_iter()
                .map(|helper| RuntimeHelperBinding::new(helper, helper_address(helper)))
                .collect();
            entries
        })
        .as_ref()
}

fn helper_address(helper: dreamvm_native_code::NativeHelper) -> usize {
    use dreamvm_native_code::NativeHelper;

    match helper {
        NativeHelper::MoveXX => shim_move_x_x as *const () as usize,
        NativeHelper::MoveLiteralX => shim_move_lit_x as *const () as usize,
        NativeHelper::MoveXY => shim_move_x_y as *const () as usize,
        NativeHelper::MoveYX => shim_move_y_x as *const () as usize,
        NativeHelper::MoveLiteralY => shim_move_lit_y as *const () as usize,
        NativeHelper::Allocate => shim_allocate as *const () as usize,
        NativeHelper::Deallocate => shim_deallocate as *const () as usize,
        NativeHelper::HeapNeed => shim_heap_need as *const () as usize,
        NativeHelper::AppendCallExt => shim_append_call_ext as *const () as usize,
        NativeHelper::AppendNilRhsCachedX => shim_append_nil_rhs_cached_x as *const () as usize,
        NativeHelper::AppendNilRhsX => shim_append_nil_rhs_x as *const () as usize,
        NativeHelper::Bif2 => shim_bif2 as *const () as usize,
        NativeHelper::Bif1 => shim_bif1 as *const () as usize,
        NativeHelper::BsStartMatch => shim_bs_start_match as *const () as usize,
        NativeHelper::BsMatch => shim_bs_match as *const () as usize,
        NativeHelper::BsGetBinary2 => shim_bs_get_binary2 as *const () as usize,
        NativeHelper::IsEqExact => shim_is_eq_exact as *const () as usize,
        NativeHelper::IsGe => shim_is_ge as *const () as usize,
        NativeHelper::IsLt => shim_is_lt as *const () as usize,
        NativeHelper::IsInteger => shim_is_integer as *const () as usize,
        NativeHelper::IsAtom => shim_is_atom as *const () as usize,
        NativeHelper::IsPid => shim_is_pid as *const () as usize,
        NativeHelper::IsNil => shim_is_nil as *const () as usize,
        NativeHelper::IsList => shim_is_list as *const () as usize,
        NativeHelper::IsNonemptyList => shim_is_nonempty_list as *const () as usize,
        NativeHelper::IsTuple => shim_is_tuple as *const () as usize,
        NativeHelper::IsMap => shim_is_map as *const () as usize,
        NativeHelper::IsFloat => shim_is_float as *const () as usize,
        NativeHelper::IsNumber => shim_is_number as *const () as usize,
        NativeHelper::IsBinary => shim_is_binary as *const () as usize,
        NativeHelper::IsReference => shim_is_reference as *const () as usize,
        NativeHelper::IsPort => shim_is_port as *const () as usize,
        NativeHelper::IsFunction => shim_is_function as *const () as usize,
        NativeHelper::IsFunction2 => shim_is_function2 as *const () as usize,
        NativeHelper::IsBoolean => shim_is_boolean as *const () as usize,
        NativeHelper::IsBitstring => shim_is_bitstring as *const () as usize,
        NativeHelper::TestArity => shim_test_arity as *const () as usize,
        NativeHelper::IsTaggedTuple => shim_is_tagged_tuple as *const () as usize,
        NativeHelper::SelectTupleArity => shim_select_tuple_arity as *const () as usize,
        NativeHelper::SelectVal => shim_select_val as *const () as usize,
        NativeHelper::GetTupleElement => shim_get_tuple_element as *const () as usize,
        NativeHelper::GetHd => shim_get_hd as *const () as usize,
        NativeHelper::GetTl => shim_get_tl as *const () as usize,
        NativeHelper::GetList => shim_get_list as *const () as usize,
        NativeHelper::GetMapElements => shim_get_map_elements as *const () as usize,
        NativeHelper::HasMapFields => shim_has_map_fields as *const () as usize,
        NativeHelper::IsAnyNativeRecord => shim_is_any_native_record as *const () as usize,
        NativeHelper::IsNativeRecord => shim_is_native_record as *const () as usize,
        NativeHelper::GetRecordElements => shim_get_record_elements as *const () as usize,
        NativeHelper::IsRecordAccessible => shim_is_record_accessible as *const () as usize,
        NativeHelper::GetRecordField => shim_get_record_field as *const () as usize,
        NativeHelper::PutList => shim_put_list as *const () as usize,
        NativeHelper::PutMapAssoc => shim_put_map_assoc as *const () as usize,
        NativeHelper::PutMapExact => shim_put_map_exact as *const () as usize,
        NativeHelper::PutRecord => shim_put_record as *const () as usize,
        NativeHelper::PutTuple => shim_put_tuple as *const () as usize,
        NativeHelper::StoreBool => shim_store_bool as *const () as usize,
        NativeHelper::StoreInt => shim_store_int as *const () as usize,
        NativeHelper::FilterRemNeZero => shim_filter_rem_ne_zero as *const () as usize,
        NativeHelper::SpillFrame => shim_spill_frame as *const () as usize,
        NativeHelper::TypedCurrentSpill => shim_typed_current_spill as *const () as usize,
        NativeHelper::RawTailUnwind => shim_raw_tail_unwind as *const () as usize,
        NativeHelper::ProcessExitContinue => shim_process_exit_continue as *const () as usize,
        NativeHelper::ProcessExitWait => shim_process_exit_wait as *const () as usize,
        NativeHelper::ProcessLoopRecPeek => shim_process_loop_rec_peek as *const () as usize,
        NativeHelper::ProcessLoopRecEnd => shim_process_loop_rec_end as *const () as usize,
        NativeHelper::ProcessSend => shim_process_send as *const () as usize,
        NativeHelper::ProcessRemoveMessage => shim_process_remove_message as *const () as usize,
        NativeHelper::ProcessWaitDrain => shim_process_wait_drain as *const () as usize,
        NativeHelper::CountersAddCallExt => shim_counters_add_call_ext as *const () as usize,
    }
}

#[cfg(all(test, feature = "unsafe-jit"))]
mod tests {
    use std::ptr;
    use std::sync::Arc;

    use dreamvm_ir::{BsFieldFlags, BsMatchCommand, Register};
    use dreamvm_term::{BinaryMatchContext, Term, fixnum::FIXNUM_MAX};

    use crate::frame::{
        JITFRAME_DEOPT, JITFRAME_OK, JITFRAME_PROCESS_EXIT, JITFRAME_PROCESS_STEP_WAIT, JitFrame,
        X_REG_COUNT,
    };

    use super::shim_bs_match;
    use super::{
        shim_bif1, shim_bs_get_binary2, shim_counters_add_call_ext, shim_filter_rem_ne_zero,
        shim_process_exit_wait, shim_store_bool, shim_store_int,
    };

    fn dispatch_test_bif(
        bif_table: &dreamvm_bif_erlang::BifTable,
        module: &str,
        function: &str,
        args: &[Term],
    ) -> Term {
        let bif = bif_table
            .lookup(module, function, args.len() as u32)
            .unwrap_or_else(|| panic!("missing {module}:{function}/{}", args.len()));
        match bif_table.dispatch(bif, args) {
            dreamvm_error::NativeOutcome::Return(result) => result,
            other => panic!("{module}:{function}/{} returned {other:?}", args.len()),
        }
    }

    fn frame_for(x_regs: &mut [Term]) -> JitFrame {
        JitFrame {
            header: JitFrame::abi_header(),
            bif_table: ptr::null(),
            module: ptr::null(),
            call_stack: ptr::null_mut(),
            unwind: ptr::null_mut(),
            process_ctx: ptr::null_mut(),
            x_regs: x_regs.as_mut_ptr(),
            y_regs: ptr::null_mut(),
            y_len: 0,
            y_cap: 0,
            stack_words: 0,
            fast_stack_limit: usize::MAX,
            cont_stack: ptr::null_mut(),
            cont_len: 0,
            cont_cap: 0,
            entry_label: 0,
            native_yield_allowed: 0,
            native_resume_label: 0,
            native_resume_cont_id: 0,
            native_resume_x0: 0,
            native_resume_y0: 0,
            native_resume_y_len: 0,
            native_resume_ip: 0,
            process_resume_ip: 0,
            process_step_tag: 0,
            legacy_abi12_reserved_0: 0,
            legacy_abi12_reserved_1: 0,
            append_nil_cache_src: 0,
            append_nil_cache_word: 0,
            append_nil_cache_raw_cost: 0,
            append_nil_cache_valid: 0,
            fcalls: 4000,
            status: JITFRAME_OK,
            exception_ptr: ptr::null_mut(),
        }
    }

    #[test]
    fn bs_match_never_matches_rolls_back_prefix_and_skips_suffix() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::match_context(BinaryMatchContext::from_bytes(Arc::from([0xa5_u8])));
        x[1] = Term::int(11);
        x[2] = Term::int(22);
        let commands = [
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 4,
                unit: 1,
                dst: Register::X(1),
            },
            BsMatchCommand::NeverMatches,
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 4,
                unit: 1,
                dst: Register::X(2),
            },
        ];
        let mut frame = frame_for(&mut x);

        assert_eq!(
            shim_bs_match(
                &mut frame,
                0,
                0,
                commands.as_ptr().expose_provenance() as u64,
                commands.len() as u64,
            ),
            1
        );
        assert_eq!(frame.status, JITFRAME_OK);
        assert_eq!(x[0].as_match_context().unwrap().bit_pos(), 0);
        assert_eq!(x[1], Term::int(11));
        assert_eq!(x[2], Term::int(22));
    }

    #[test]
    fn bs_match_unrepresentable_fixed_product_fails_without_writes() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::match_context(BinaryMatchContext::from_bytes(Arc::from([])));
        x[1] = Term::int(11);
        let commands = [BsMatchCommand::Integer {
            live: 0,
            flags: BsFieldFlags::default(),
            size: 1_u64 << 63,
            unit: 2,
            dst: Register::X(1),
        }];
        let mut frame = frame_for(&mut x);

        assert_eq!(
            shim_bs_match(
                &mut frame,
                0,
                0,
                commands.as_ptr().expose_provenance() as u64,
                commands.len() as u64,
            ),
            1
        );
        assert_eq!(frame.status, JITFRAME_OK);
        assert_eq!(x[0].as_match_context().unwrap().bit_pos(), 0);
        assert_eq!(x[1], Term::int(11));
    }

    #[test]
    fn counters_add_helper_commits_only_after_all_checks() {
        let bif_table = dreamvm_bif_erlang::BifTable::new();
        let counter =
            dispatch_test_bif(&bif_table, "counters", "new", &[Term::int(1), Term::nil()]);
        let total = |counter: &Term| {
            dispatch_test_bif(
                &bif_table,
                "counters",
                "get",
                &[counter.clone(), Term::int(1)],
            )
            .as_int()
            .expect("counter total remains a fixnum")
        };

        let mut success_x = vec![Term::nil(); X_REG_COUNT];
        success_x[0] = counter.clone();
        success_x[1] = Term::int(1);
        success_x[2] = Term::int(7);
        let mut success_frame = frame_for(&mut success_x);
        let success_budget = success_frame.fcalls;
        assert_eq!(
            shim_counters_add_call_ext(&mut success_frame, 0, 0, 0, 0),
            0
        );
        assert_eq!(success_frame.status, JITFRAME_OK);
        assert_eq!(success_frame.fcalls, success_budget - 1);
        assert!(matches!(
            success_x[0].view(),
            dreamvm_term::ReprView::Atom(atom) if atom.atom().as_str() == "ok"
        ));
        assert_eq!(total(&counter), 7);

        let invalid = vec![
            vec![Term::int(0), Term::int(1), Term::int(1)],
            vec![counter.clone(), Term::int(0), Term::int(1)],
            vec![
                counter.clone(),
                Term::int(1),
                Term::atom("not_an_increment".parse().expect("test atom")),
            ],
        ];
        for mut x_regs in invalid {
            x_regs.resize(X_REG_COUNT, Term::nil());
            let mut frame = frame_for(&mut x_regs);
            let budget = frame.fcalls;
            assert_eq!(shim_counters_add_call_ext(&mut frame, 0, 0, 0, 0), 1);
            assert_eq!(frame.status, JITFRAME_DEOPT);
            assert_eq!(
                frame.fcalls, budget,
                "failed validation must not charge the BIF body"
            );
            assert_eq!(total(&counter), 7, "failed validation cannot update");
        }
    }

    #[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
    #[test]
    fn bs_match_counter_marks_the_shared_context_fallback() {
        dreamvm_interp::reset_bs_match_observability();
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::match_context(BinaryMatchContext::from_bytes(Arc::from([0_u8, 0, 0, 7])));
        let sibling = x[0].clone();
        let commands = [BsMatchCommand::Integer {
            live: 0,
            flags: BsFieldFlags::default(),
            size: 32,
            unit: 1,
            dst: Register::X(1),
        }];
        let mut frame = frame_for(&mut x);

        assert_eq!(
            shim_bs_match(
                &mut frame,
                0,
                0,
                commands.as_ptr().expose_provenance() as u64,
                commands.len() as u64,
            ),
            0
        );
        assert_eq!(
            dreamvm_interp::bs_match_observability_snapshot(),
            dreamvm_interp::BsMatchObservability {
                match_attempts: 1,
                helper_core_entries: 1,
                unique_projections: 0,
                shared_fallbacks: 1,
                cursor_commits: 1,
                mismatch_rollbacks: 0,
            }
        );
        assert_eq!(
            sibling.as_match_context().unwrap().bit_pos(),
            0,
            "fallback must not mutate the shared sibling"
        );
        assert_eq!(x[1], Term::int(7));
    }

    /// `shim_store_bool` caches immediate `true` and `false` atoms in
    /// process-independent statics shared by every scheduler thread.
    #[test]
    fn store_bool_caches_immediate_atoms() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        let mut frame = frame_for(&mut x);

        // result != 0 -> the `true` atom.
        shim_store_bool(&mut frame, 0, 1, 0, 0);
        let stored_true = x[0].clone();
        assert_eq!(stored_true, Term::atom("true".parse().unwrap()));
        assert!(
            stored_true.is_atomically_owned(),
            "cached `true` term must be safe to clone and drop across schedulers"
        );

        // result == 0 -> the `false` atom.
        shim_store_bool(&mut frame, 0, 0, 0, 0);
        let stored_false = x[0].clone();
        assert_eq!(stored_false, Term::atom("false".parse().unwrap()));
        assert!(
            stored_false.is_atomically_owned(),
            "cached `false` term must be safe to clone and drop across schedulers"
        );
    }

    #[test]
    fn store_int_overwrites_fixnum_slot() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::int(1);
        let mut frame = frame_for(&mut x);

        shim_store_int(&mut frame, 0, 42, 0, 0);

        assert_eq!(x[0], Term::int(42));
    }

    #[test]
    fn store_int_overwrites_heap_slot_drop_safely() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::cons(Term::int(1), Term::nil());
        let mut frame = frame_for(&mut x);

        shim_store_int(&mut frame, 0, 42, 0, 0);

        assert_eq!(x[0], Term::int(42));
    }

    #[test]
    fn bs_get_binary2_overflow_follows_the_fail_branch() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::int(1_i64 << 58);
        let mut frame = frame_for(&mut x);
        let packed = 2_u64 | (64_u64 << 32);

        let status = shim_bs_get_binary2(&mut frame, 0, 1, 0, packed);

        assert_eq!(status, 1);
        assert_eq!(frame.status, JITFRAME_OK);
    }

    #[test]
    fn bs_get_binary2_non_small_and_noninteger_fail_without_deopt() {
        for size in [
            // One past OTP's i60 small range is still a DREAM i61 immediate.
            Term::int(1_i64 << 59),
            Term::atom("not_integer".parse().expect("atom")),
        ] {
            let mut x = vec![Term::nil(); X_REG_COUNT];
            x[0] = size;
            let mut frame = frame_for(&mut x);
            let packed = 2_u64 | (64_u64 << 32);

            let status = shim_bs_get_binary2(&mut frame, 0, 1, 0, packed);

            assert_eq!(status, 1);
            assert_eq!(frame.status, JITFRAME_OK);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn bs_get_binary2_maximum_word_product_reaches_extraction() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::int((usize::MAX / 64) as i64);
        x[1] = Term::match_context(BinaryMatchContext::from_bytes(Arc::from([])));
        let mut frame = frame_for(&mut x);
        let packed = 2_u64 | (64_u64 << 32);

        let status = shim_bs_get_binary2(&mut frame, 0, 1, 0, packed);

        assert_eq!(status, 1, "the empty context is shorter than the field");
        assert_eq!(frame.status, JITFRAME_OK);
    }

    #[test]
    fn filter_rem_ne_zero_builds_filtered_list_and_charges() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::cons(
            Term::int(2),
            Term::cons(
                Term::int(3),
                Term::cons(Term::int(4), Term::cons(Term::int(5), Term::nil())),
            ),
        );
        x[1] = Term::int(2);
        let mut frame = frame_for(&mut x);
        let cost_pack = 1_u64 | (2_u64 << 16) | (3_u64 << 32) | (4_u64 << 48);

        let status = shim_filter_rem_ne_zero(&mut frame, 0, 0, 1, cost_pack);

        assert_eq!(status, 0);
        assert_eq!(
            x[0],
            Term::cons(Term::int(3), Term::cons(Term::int(5), Term::nil()))
        );
        assert_eq!(frame.fcalls, 3982);
    }

    /// The shim drains a continuation-reported charge, not just the
    /// descriptor's. `erlang:length/1` reports the cells it walked
    /// (`32 / 16 = 2`) rather than pre-walking the spine to price the call.
    #[test]
    fn bif_shim_charges_dynamic_registry_cost() {
        let bif_table = dreamvm_bif_erlang::BifTable::new();
        let length = bif_table
            .lookup("erlang", "length", 1)
            .expect("erlang:length/1 BIF");
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = (0..32)
            .rev()
            .fold(Term::nil(), |tail, n| Term::cons(Term::int(n), tail));
        let mut frame = frame_for(&mut x);
        let mut unwind = Vec::new();
        frame.bif_table = &bif_table;
        frame.unwind = &mut unwind;

        let status = shim_bif1(&mut frame, 0, u64::from(length.index()), 0, 1);

        assert_eq!(status, 0);
        assert_eq!(x[1], Term::int(32));
        assert_eq!(frame.fcalls, 3998, "32 cells at 16 per reduction charge 2");
    }

    #[test]
    fn bif_shim_charges_construction_resolved_overlay_cost() {
        fn identity(args: &[Term]) -> dreamvm_error::NativeOutcome {
            dreamvm_error::NativeOutcome::Return(args[0].clone())
        }
        static ROWS: [dreamvm_error::EmbeddedBifCost; 1] = [dreamvm_error::EmbeddedBifCost {
            pole: dreamvm_error::BifCostPole::Stateless,
            module: "jit_overlay",
            function: "identity",
            arity: 1,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
            cost: 29,
        }];
        let mut bif_table = dreamvm_bif_erlang::BifTable::with_capabilities_and_cost_overlay(
            &[],
            dreamvm_error::EmbeddedBifCostOverlay::new(&ROWS),
        );
        bif_table.extend_entries([dreamvm_error::BifRegistration {
            module: "jit_overlay",
            function: "identity",
            arity: 1,
            cost_model: dreamvm_error::BifCostModel::Constant(1),
            func: identity,
            cost_metadata: dreamvm_error::BifCostMetadata::declared(
                dreamvm_error::DeclaredBifCostProvenance::Default,
                dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_error::BifSchedule::Normal,
                dreamvm_error::NativeAuthoringSurface::DreamBif,
                dreamvm_error::DeclaredBifCostKind::Default,
                None,
            ),
            capability: None,
            visibility: dreamvm_error::BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        }]);
        let bif = bif_table
            .lookup("jit_overlay", "identity", 1)
            .expect("overlay test BIF");
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::int(7);
        let mut frame = frame_for(&mut x);
        let mut unwind = Vec::new();
        frame.bif_table = &bif_table;
        frame.unwind = &mut unwind;

        let status = shim_bif1(&mut frame, 0, u64::from(bif.index()), 0, 1);

        assert_eq!(status, 0);
        assert_eq!(x[1], Term::int(7));
        assert_eq!(frame.fcalls, 3971, "resolved overlay cost must charge 29");
    }

    #[test]
    fn filter_rem_ne_zero_deopts_on_zero_divisor() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        let original = Term::cons(Term::int(2), Term::nil());
        x[0] = original.clone();
        x[1] = Term::int(0);
        let mut frame = frame_for(&mut x);

        let status = shim_filter_rem_ne_zero(&mut frame, 0, 0, 1, 0);

        assert_eq!(status, u64::from(JITFRAME_DEOPT));
        assert_eq!(x[0], original);
    }

    #[test]
    fn filter_rem_ne_zero_reserves_the_fused_output_before_allocating() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        let original = Term::cons(
            Term::int(1),
            Term::cons(Term::int(3), Term::cons(Term::int(5), Term::nil())),
        );
        x[0] = original.clone();
        x[1] = Term::int(2);
        let mut frame = frame_for(&mut x);

        dreamvm_gc::arm_alloc_pressure_cap(5, 0);
        let status = shim_filter_rem_ne_zero(&mut frame, 0, 0, 1, 0);
        let requested = dreamvm_gc::take_young_capacity_request();
        dreamvm_gc::clear_alloc_pressure_cap();

        assert_eq!(status, u64::from(JITFRAME_DEOPT));
        assert_eq!(requested, Some(7));
        assert_eq!(x[0], original, "a reservation deopt must not allocate");
    }

    #[test]
    fn filter_rem_ne_zero_deopts_past_the_cell_backstop() {
        // A well-typed list LONGER than the fairness backstop deopts, leaving the
        // args untouched for the interpreter re-run. Exercises the cap path via
        // the inner fn with a tiny explicit cap (no 64K-cell list needed). The
        // default backstop (65536) keeps sieve-scale lists fully native.
        let mut x = vec![Term::nil(); X_REG_COUNT];
        let list = (1..=6)
            .rev()
            .fold(Term::nil(), |tl, n| Term::cons(Term::int(n), tl));
        x[0] = list.clone();
        x[1] = Term::int(2);
        let mut frame = frame_for(&mut x);

        let status = super::shims_impl::filter_rem_ne_zero_inner(&mut frame, 0, 0, 1, 0, 3);

        assert_eq!(status, u64::from(JITFRAME_DEOPT));
        assert_eq!(
            x[0], list,
            "a cap deopt must leave the source list untouched"
        );
    }

    #[test]
    fn filter_rem_ne_zero_completes_past_the_former_cell_limit() {
        const FORMER_FILTER_MAX_CELLS: i64 = 8_192;

        let mut x = vec![Term::nil(); X_REG_COUNT];
        let last = FORMER_FILTER_MAX_CELLS + 2;
        x[0] = (2..=last)
            .rev()
            .fold(Term::nil(), |tail, n| Term::cons(Term::int(n), tail));
        x[1] = Term::int(1);
        let mut frame = frame_for(&mut x);

        let status = super::shims_impl::filter_rem_ne_zero_inner(
            &mut frame,
            0,
            0,
            1,
            0,
            super::shims_impl::DEFAULT_FILTER_MAX_CELLS,
        );

        assert_eq!(status, 0, "the long native filter must complete");
        assert_eq!(x[0], Term::nil(), "division by one removes every cell");
    }

    #[test]
    fn process_exit_wait_does_not_address_legacy_reserved_words() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        let mut frame = frame_for(&mut x);
        let mut unwind = Vec::new();
        frame.unwind = &mut unwind;
        frame.legacy_abi12_reserved_0 = 0x1122_3344_5566_7788;
        frame.legacy_abi12_reserved_1 = 0x8877_6655_4433_2211;

        let packed = 123_u64 << 32;
        let status = shim_process_exit_wait(&mut frame, 0, packed, 0, 0);

        assert_eq!(status, u64::from(JITFRAME_PROCESS_EXIT));
        assert_eq!(frame.process_resume_ip, 123);
        assert_eq!(frame.process_step_tag, JITFRAME_PROCESS_STEP_WAIT);
        assert_eq!(frame.legacy_abi12_reserved_0, 0x1122_3344_5566_7788);
        assert_eq!(frame.legacy_abi12_reserved_1, 0x8877_6655_4433_2211);
        assert_eq!(unwind.len(), 1);
        assert_eq!(unwind[0].resume_ip, 123);
        assert!(unwind[0].y_frame.is_empty());
    }

    #[test]
    fn store_int_promotes_out_of_fixnum_range() {
        let mut x = vec![Term::nil(); X_REG_COUNT];
        x[0] = Term::int(1);
        let mut frame = frame_for(&mut x);
        let promoted = FIXNUM_MAX + 1;

        shim_store_int(&mut frame, 0, promoted as u64, 0, 0);

        assert_eq!(x[0], Term::int(promoted));
        assert!(x[0].is_bigint());
    }
}

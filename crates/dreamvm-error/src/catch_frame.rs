//! [`CatchFrame`] -- the data shape pushed at a `try` / `catch` entry.
//!
//! The dispatch loop in `dreamvm-interp` allocates `CatchFrame` values on
//! its virtual stack when entering a `try` block. When an exception is
//! raised, the interpreter walks the virtual stack to find the nearest
//! `CatchFrame` and jumps to the recorded resume label.
//!
//! This crate owns the data shape; the unwinding logic lives in
//! `dreamvm-interp` (per the scope doc's out-of-domain section).

/// Data pushed to the virtual stack at a `try` / `catch` entry.
///
/// The interpreter creates one of these per `try` block. On raise,
/// `dreamvm-interp` scans its virtual stack for the nearest `CatchFrame`
/// and uses `label` to resume execution at the corresponding catch handler.
#[derive(Debug, Clone, PartialEq)]
pub struct CatchFrame {
    /// The bytecode label to jump to when an exception matches this frame.
    pub label: u32,
    /// Process call-stack depth at the `try` entry, used to unwind the call
    /// stack when an exception is raised inside a callee that was entered
    /// after the `try`/`catch` frame was pushed.
    pub stack_depth: u32,
    /// Y-stack watermark (`y_top`) at the `try` / `catch` entry.
    ///
    /// `raise_exception` restores `ProcessImpl::y_top` to this value when
    /// unwinding to this frame.  The physical `y_stack` buffer is NOT
    /// truncated: slots above the restored watermark are *latent*, preserving
    /// data from the pre-catch frame so that a subsequent (outer) catch can
    /// see the original values.
    ///
    /// OTP mirrors this via E-pointer semantics in
    /// `erts/emulator/beam/beam_common.c:468-558` (`handle_error`): the C BEAM
    /// moves E back to the frame base without zeroing memory above it, so data
    /// above E is latent and accessible again once E moves back up.
    pub y_stack_depth: u32,
    /// Logical BEAM-stack words at the `try` / `catch` entry, including saved
    /// continuation-pointer words. DREAM restores this with `y_stack_depth`
    /// so exception unwinding preserves OTP's combined heap/stack accounting.
    pub stack_words: u32,
    /// Process heap top at the `try` entry, used to recover heap
    /// allocations made for binary terms inside the `try` body.
    pub heap_top: u32,
}

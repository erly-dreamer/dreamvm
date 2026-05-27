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
    /// Process Y-stack depth at the `try` entry.
    ///
    /// When an exception is raised from inside a callee that grew the Y-stack
    /// (via `Allocate`) after the `try` frame was pushed, the unwind must also
    /// truncate `y_stack` back to this depth. Without this snapshot, the callee's
    /// Y-frame slots are left alive on the stack after the unwind, corrupting
    /// subsequent Y-register accesses in the handler body.
    ///
    /// OTP mirrors this via its stack pointer (E) unwinding in
    /// `erts/emulator/beam/beam_common.c:468-558` (`handle_error`): the C BEAM
    /// restores E to the continuation pointer's frame base, discarding all
    /// Y-register slots pushed inside the catch body.
    pub y_stack_depth: u32,
    /// Process heap top at the `try` entry, used to recover heap
    /// allocations made for binary terms inside the `try` body.
    pub heap_top: u32,
}

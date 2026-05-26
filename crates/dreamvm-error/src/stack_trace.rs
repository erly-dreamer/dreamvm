//! [`StackTrace`], [`StackFrame`], and [`Location`].
//!
//! Stack traces are captured as a bounded ring of [`StackFrame`] values.
//! The default capacity is [`DEFAULT_BACKTRACE_SIZE`](crate::DEFAULT_BACKTRACE_SIZE)
//! (8, matching OTP's `DEFAULT_BACKTRACE_SIZE`). Frames are stored most-
//! recent first; when the ring is full, the oldest frame is discarded on
//! each push.

use crate::DEFAULT_BACKTRACE_SIZE;
use dreamvm_term::AtomIndex;

/// A raw stack trace: a bounded sequence of [`StackFrame`]s.
///
/// Capped at [`DEFAULT_BACKTRACE_SIZE`](crate::DEFAULT_BACKTRACE_SIZE) frames
/// by default. Frames are in LIFO order (most recent first).
///
/// ## Capture vs materialisation
///
/// v0.1 frames carry resolved MFA + location data directly (no JIT at v0.1).
/// A `materialized` flag was considered but removed: no v0.1 consumer reads
/// it, and the JIT-debug-info materialisation path it was guarding lands at
/// v0.4 with `dreamvm-jit-cranelift`. It will be added back then.
///
/// ## "No trace" sentinel
///
/// Use [`StackTrace::empty()`] when no trace is needed (e.g. `exit` exceptions).
/// [`StackTrace::is_empty()`] is the idiomatic test for the "no trace" case.
#[derive(Debug, Clone, PartialEq)]
pub struct StackTrace {
    frames: Vec<StackFrame>,
}

impl StackTrace {
    /// Returns an empty stack trace.
    ///
    /// Used when no stack trace is requested (e.g. for `exit` exceptions
    /// that don't require one).
    pub fn empty() -> Self {
        Self { frames: Vec::new() }
    }

    /// Returns a new, empty stack trace ready to accept up to
    /// [`DEFAULT_BACKTRACE_SIZE`](crate::DEFAULT_BACKTRACE_SIZE) frames.
    pub fn new() -> Self {
        Self {
            frames: Vec::with_capacity(DEFAULT_BACKTRACE_SIZE),
        }
    }

    /// Pushes a frame onto the trace.
    ///
    /// Frames are stored in LIFO order (most recent at index 0). The list is
    /// bounded at [`DEFAULT_BACKTRACE_SIZE`](crate::DEFAULT_BACKTRACE_SIZE):
    /// when full, the oldest frame (last element) is dropped on each push.
    ///
    /// O(n) per push due to `insert(0, ...)`; acceptable because N <= 8.
    pub fn push(&mut self, frame: StackFrame) {
        if self.frames.len() == DEFAULT_BACKTRACE_SIZE {
            self.frames.pop();
        }
        self.frames.insert(0, frame);
    }

    /// Returns the frames in LIFO order (most recent first).
    pub fn frames(&self) -> &[StackFrame] {
        &self.frames
    }

    /// Returns the number of frames currently in the trace.
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` if the trace has no frames.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

impl Default for StackTrace {
    fn default() -> Self {
        Self::new()
    }
}

/// A single stack frame: either an Erlang BEAM frame or a Rust native frame.
///
/// Cross-language shape: the interpreter emits `Erlang` frames; BIFs and
/// native hooks emit `Rust` frames. v0.1 Rust frames carry only a static
/// name; richer DWARF-resolved shapes land at v0.2+ with the `#[bif]`
/// macro.
#[derive(Debug, Clone, PartialEq)]
pub enum StackFrame {
    /// An Erlang / Elixir / Gleam BEAM frame.
    Erlang {
        /// Module atom index.
        module: AtomIndex,
        /// Function atom index.
        function: AtomIndex,
        /// Function arity.
        arity: u32,
        /// Optional source location (file + line), resolved from the loaded
        /// module's debug info. `None` if debug info is absent.
        location: Option<Location>,
    },
    /// A Rust native frame (BIF or runtime hook).
    ///
    /// v0.1 shape is minimal: only a static name is carried. The
    /// `#[bif]` macro at v0.2 will emit richer frames.
    Rust {
        /// Module path or function name, e.g. `"dreamvm_bif_erlang::arith::add"`.
        name: &'static str,
    },
}

/// Source location for an Erlang stack frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    /// Atom index for the source file path.
    ///
    /// Stored as `AtomIndex` rather than `String` because file paths recur
    /// heavily across frames in a stack trace (every frame in the same module
    /// shares the same file path). Interning the path avoids a per-frame heap
    /// allocation and allows O(1) equality comparison between locations.
    pub file: AtomIndex,
    /// Source line number (1-based).
    pub line: u32,
}

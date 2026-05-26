//! Tests for `StackTrace` push/cap/depth/LIFO behaviour.

use dreamvm_error::{DEFAULT_BACKTRACE_SIZE, StackFrame, StackTrace};
use dreamvm_term::AtomIndex;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_idx(name: &str) -> AtomIndex {
    let a: Atom = name.parse().expect("valid atom");
    AtomIndex::pack(a, 1, 0)
}

fn erlang_frame(module: &str, function: &str, arity: u32) -> StackFrame {
    StackFrame::Erlang {
        module: atom_idx(module),
        function: atom_idx(function),
        arity,
        location: None,
    }
}

fn rust_frame(name: &'static str) -> StackFrame {
    StackFrame::Rust { name }
}

// ---------------------------------------------------------------------------
// Empty trace
// ---------------------------------------------------------------------------

#[test]
fn empty_trace_has_zero_depth() {
    let t = StackTrace::empty();
    assert_eq!(t.depth(), 0);
    assert!(t.is_empty());
}

#[test]
fn new_trace_starts_empty() {
    let t = StackTrace::new();
    assert!(t.is_empty());
    assert_eq!(t.frames(), &[]);
}

// ---------------------------------------------------------------------------
// LIFO order: most-recent first
// ---------------------------------------------------------------------------

#[test]
fn frames_are_most_recent_first() {
    let mut t = StackTrace::new();
    let f1 = erlang_frame("mod", "f1", 0);
    let f2 = erlang_frame("mod", "f2", 1);
    t.push(f1.clone());
    t.push(f2.clone());
    let frames = t.frames();
    assert_eq!(frames[0], f2, "most recently pushed is first");
    assert_eq!(frames[1], f1, "earlier push is second");
}

// ---------------------------------------------------------------------------
// Depth tracking
// ---------------------------------------------------------------------------

#[test]
fn depth_increments_on_push() {
    let mut t = StackTrace::new();
    assert_eq!(t.depth(), 0);
    t.push(erlang_frame("m", "f", 0));
    assert_eq!(t.depth(), 1);
    t.push(erlang_frame("m", "g", 1));
    assert_eq!(t.depth(), 2);
}

// ---------------------------------------------------------------------------
// Capacity cap: DEFAULT_BACKTRACE_SIZE (8)
// ---------------------------------------------------------------------------

#[test]
fn push_9_frames_only_last_8_retained() {
    // Push 9 frames; the oldest (frame 0, pushed first) must be evicted.
    let mut t = StackTrace::new();
    for n in 0..9u32 {
        t.push(erlang_frame("mod", "f", n));
    }
    assert_eq!(
        t.depth(),
        DEFAULT_BACKTRACE_SIZE,
        "depth must be capped at DEFAULT_BACKTRACE_SIZE"
    );
    // Frame 8 (pushed last) must be at index 0 (most recent).
    if let StackFrame::Erlang { arity, .. } = &t.frames()[0] {
        assert_eq!(*arity, 8, "most recent frame is at index 0");
    } else {
        panic!("expected Erlang frame at index 0");
    }
    // Frame 1 (pushed second) must be at index 7 (oldest retained).
    if let StackFrame::Erlang { arity, .. } = &t.frames()[DEFAULT_BACKTRACE_SIZE - 1] {
        assert_eq!(*arity, 1, "oldest retained frame is at last index");
    } else {
        panic!("expected Erlang frame at last index");
    }
}

#[test]
fn push_exactly_8_frames_all_retained() {
    let mut t = StackTrace::new();
    for n in 0..8u32 {
        t.push(erlang_frame("mod", "f", n));
    }
    assert_eq!(t.depth(), DEFAULT_BACKTRACE_SIZE);
}

// ---------------------------------------------------------------------------
// Depth 0: push on a zero-capacity trace (edge case)
// Push to a StackTrace that has already been filled then drained manually
// is not directly testable -- we test the "push once, at boundary" case.
// ---------------------------------------------------------------------------

#[test]
fn trace_does_not_panic_at_max_depth() {
    let mut t = StackTrace::new();
    // Push well past the limit.
    for n in 0..64u32 {
        t.push(erlang_frame("mod", "f", n));
    }
    // No panic; depth is capped.
    assert_eq!(t.depth(), DEFAULT_BACKTRACE_SIZE);
}

// ---------------------------------------------------------------------------
// Mixed Erlang and Rust frames
// ---------------------------------------------------------------------------

#[test]
fn rust_and_erlang_frames_coexist() {
    let mut t = StackTrace::new();
    t.push(erlang_frame("mymod", "myfun", 2));
    t.push(rust_frame("dreamvm_bif_erlang::arith::add"));
    let frames = t.frames();
    assert_eq!(frames.len(), 2);
    assert!(
        matches!(&frames[0], StackFrame::Rust { name } if *name == "dreamvm_bif_erlang::arith::add"),
        "Rust frame is most recent"
    );
    assert!(
        matches!(&frames[1], StackFrame::Erlang { arity: 2, .. }),
        "Erlang frame is second"
    );
}

// ---------------------------------------------------------------------------
// is_empty consistency
// ---------------------------------------------------------------------------

#[test]
fn is_empty_false_after_push() {
    let mut t = StackTrace::new();
    t.push(erlang_frame("m", "f", 0));
    assert!(!t.is_empty());
}

// ---------------------------------------------------------------------------
// DEFAULT_BACKTRACE_SIZE matches OTP
// ---------------------------------------------------------------------------

#[test]
fn default_backtrace_size_is_8() {
    // OTP's DEFAULT_BACKTRACE_SIZE is 8 (error.h:207).
    assert_eq!(DEFAULT_BACKTRACE_SIZE, 8);
}

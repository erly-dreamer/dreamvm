//! Tests for `Class` and `CatchFrame`.

use dreamvm_error::{CatchFrame, Class};

// ---------------------------------------------------------------------------
// Class::as_str
// ---------------------------------------------------------------------------

#[test]
fn class_error_as_str_is_error() {
    assert_eq!(Class::Error.as_str(), "error");
}

#[test]
fn class_exit_as_str_is_exit() {
    assert_eq!(Class::Exit.as_str(), "exit");
}

#[test]
fn class_throw_as_str_is_throw() {
    assert_eq!(Class::Throw.as_str(), "throw");
}

// ---------------------------------------------------------------------------
// Class::freason_tag matches OTP EXTAG_* values (error.h lines 49-51)
// ---------------------------------------------------------------------------

#[test]
fn error_freason_tag_is_0() {
    // OTP: EXTAG_ERROR = 0
    assert_eq!(Class::Error.freason_tag(), 0);
}

#[test]
fn exit_freason_tag_is_1() {
    // OTP: EXTAG_EXIT = 1
    assert_eq!(Class::Exit.freason_tag(), 1);
}

#[test]
fn throw_freason_tag_is_2() {
    // OTP: EXTAG_THROWN = 2
    assert_eq!(Class::Throw.freason_tag(), 2);
}

// ---------------------------------------------------------------------------
// CatchFrame field access
// ---------------------------------------------------------------------------

#[test]
fn catch_frame_fields_roundtrip() {
    let cf = CatchFrame {
        label: 42,
        stack_depth: 7,
        y_stack_depth: 3,
        stack_words: 5,
        heap_top: 1024,
    };
    assert_eq!(cf.label, 42);
    assert_eq!(cf.stack_depth, 7);
    assert_eq!(cf.y_stack_depth, 3);
    assert_eq!(cf.stack_words, 5);
    assert_eq!(cf.heap_top, 1024);
}

#[test]
fn catch_frame_clone_equals_original() {
    let cf = CatchFrame {
        label: 1,
        stack_depth: 2,
        y_stack_depth: 0,
        stack_words: 0,
        heap_top: 3,
    };
    assert_eq!(cf.clone(), cf);
}

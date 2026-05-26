//! Tests for `ExceptionFlags` bit operations.
//!
//! Verifies that the flag constants match OTP's `EXF_*` bit positions
//! from `erts/emulator/beam/error.h` and that the accessor/builder API
//! round-trips correctly.

use dreamvm_error::ExceptionFlags;

// ---------------------------------------------------------------------------
// Default / new
// ---------------------------------------------------------------------------

#[test]
fn new_flags_are_all_zero() {
    let f = ExceptionFlags::new();
    assert_eq!(f.bits(), 0);
    assert!(!f.is_panic());
    assert!(!f.is_thrown());
    assert!(!f.is_log());
    assert!(!f.is_native());
    assert!(!f.is_savetrace());
    assert!(!f.is_arglist());
    assert_eq!(f.reason_code_index(), 0);
}

#[test]
fn default_flags_are_all_zero() {
    let f = ExceptionFlags::default();
    assert_eq!(f.bits(), 0);
}

// ---------------------------------------------------------------------------
// Individual flag bit positions (match OTP EXF_* in error.h)
// ---------------------------------------------------------------------------

#[test]
fn panic_flag_is_bit_2() {
    // OTP: EXF_PANIC = 1 << (0 + EXF_OFFSET) where EXF_OFFSET = EXTAG_BITS = 2
    // So EXF_PANIC = 1 << 2 = 4.
    assert_eq!(ExceptionFlags::FLAG_PANIC, 1 << 2);
}

#[test]
fn thrown_flag_is_bit_3() {
    // OTP: EXF_THROWN = 1 << (1 + EXF_OFFSET) = 1 << 3 = 8.
    assert_eq!(ExceptionFlags::FLAG_THROWN, 1 << 3);
}

#[test]
fn log_flag_is_bit_4() {
    // OTP: EXF_LOG = 1 << (2 + EXF_OFFSET) = 1 << 4 = 16.
    assert_eq!(ExceptionFlags::FLAG_LOG, 1 << 4);
}

#[test]
fn native_flag_is_bit_5() {
    // OTP: EXF_NATIVE = 1 << (3 + EXF_OFFSET) = 1 << 5 = 32.
    assert_eq!(ExceptionFlags::FLAG_NATIVE, 1 << 5);
}

#[test]
fn savetrace_flag_is_bit_6() {
    // OTP: EXF_SAVETRACE = 1 << (4 + EXF_OFFSET) = 1 << 6 = 64.
    assert_eq!(ExceptionFlags::FLAG_SAVETRACE, 1 << 6);
}

#[test]
fn arglist_flag_is_bit_7() {
    // OTP: EXF_ARGLIST = 1 << (5 + EXF_OFFSET) = 1 << 7 = 128.
    assert_eq!(ExceptionFlags::FLAG_ARGLIST, 1 << 7);
}

// ---------------------------------------------------------------------------
// with_bits builder
// ---------------------------------------------------------------------------

#[test]
fn with_bits_sets_panic_flag() {
    let f = ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_PANIC);
    assert!(f.is_panic());
    assert!(!f.is_thrown());
}

#[test]
fn with_bits_sets_multiple_flags() {
    let f =
        ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG);
    assert!(f.is_savetrace());
    assert!(f.is_log());
    assert!(!f.is_panic());
    assert!(!f.is_thrown());
}

#[test]
fn with_bits_is_idempotent() {
    let f1 = ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_LOG);
    let f2 = f1.with_bits(ExceptionFlags::FLAG_LOG);
    assert_eq!(f1, f2);
}

// ---------------------------------------------------------------------------
// Reason code index
// ---------------------------------------------------------------------------

#[test]
fn reason_code_index_is_zero_by_default() {
    let f = ExceptionFlags::new();
    assert_eq!(f.reason_code_index(), 0);
}

#[test]
fn reason_code_index_roundtrips() {
    for index in [0u8, 1, 3, 9, 22] {
        let f = ExceptionFlags::new().with_reason_code(index);
        assert_eq!(
            f.reason_code_index(),
            index,
            "reason_code_index roundtrip failed for index={index}"
        );
    }
}

#[test]
fn reason_code_does_not_disturb_flag_bits() {
    let f = ExceptionFlags::new()
        .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG)
        .with_reason_code(3); // badarg
    assert!(f.is_savetrace());
    assert!(f.is_log());
    assert_eq!(f.reason_code_index(), 3);
}

#[test]
fn flag_bits_do_not_disturb_reason_code() {
    let f = ExceptionFlags::new()
        .with_reason_code(9) // undef
        .with_bits(ExceptionFlags::FLAG_SAVETRACE);
    assert_eq!(f.reason_code_index(), 9);
    assert!(f.is_savetrace());
}

// ---------------------------------------------------------------------------
// Reason code shift constant matches OTP EXC_OFFSET = EXF_OFFSET + EXF_BITS
// OTP: EXF_OFFSET = 2 (EXTAG_BITS), EXF_BITS = 8, so EXC_OFFSET = 10.
// ---------------------------------------------------------------------------

#[test]
fn reason_code_shift_is_10() {
    // OTP: EXC_OFFSET = EXF_OFFSET + EXF_BITS = 2 + 8 = 10.
    assert_eq!(ExceptionFlags::REASON_CODE_SHIFT, 10);
}

// ---------------------------------------------------------------------------
// CLASS_MASK matches OTP EXC_CLASSBITS
// ---------------------------------------------------------------------------

#[test]
fn class_mask_is_0b11() {
    // OTP: EXC_CLASSBITS = (1 << EXTAG_BITS) - 1 = (1 << 2) - 1 = 3 = 0b11.
    assert_eq!(ExceptionFlags::CLASS_MASK, 0b11);
}

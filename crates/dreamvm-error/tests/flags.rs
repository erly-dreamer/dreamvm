//! Public-contract tests for OTP-compatible exception flags.

use dreamvm_error::ExceptionFlags;

#[test]
fn default_is_an_unadorned_exception() {
    let flags = ExceptionFlags::default();

    assert_eq!(flags.bits(), 0);
    assert!(!flags.is_panic());
    assert!(!flags.is_thrown());
    assert!(!flags.is_log());
    assert!(!flags.is_native());
    assert!(!flags.is_savetrace());
    assert!(!flags.is_arglist());
    assert_eq!(flags.reason_code_index(), 0);
}

#[test]
fn public_constants_match_otp_error_h() {
    assert_eq!(ExceptionFlags::CLASS_MASK, 0b11);
    assert_eq!(ExceptionFlags::FLAG_PANIC, 1 << 2);
    assert_eq!(ExceptionFlags::FLAG_THROWN, 1 << 3);
    assert_eq!(ExceptionFlags::FLAG_LOG, 1 << 4);
    assert_eq!(ExceptionFlags::FLAG_NATIVE, 1 << 5);
    assert_eq!(ExceptionFlags::FLAG_SAVETRACE, 1 << 6);
    assert_eq!(ExceptionFlags::FLAG_ARGLIST, 1 << 7);
    assert_eq!(ExceptionFlags::FLAG_RESTORE_NFUNC, 1 << 8);
    assert_eq!(ExceptionFlags::FLAG_HAS_EXT_INFO, 1 << 9);
    assert_eq!(ExceptionFlags::REASON_CODE_SHIFT, 10);
    assert_eq!(ExceptionFlags::REASON_CODE_MASK, 0x7c00);
}

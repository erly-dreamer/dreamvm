//! Public-contract tests for OTP-compatible exception flags.

use dreamvm_error::{Exception, ExceptionFlags};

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

#[test]
fn constructors_expose_the_expected_flag_combinations() {
    let badarg = Exception::badarg();
    assert!(badarg.flags.is_savetrace());
    assert!(badarg.flags.is_log());
    assert_eq!(badarg.flags.reason_code_index(), 3);

    let exit = Exception::exit(0.into());
    assert!(exit.flags.is_savetrace());
    assert!(!exit.flags.is_log());

    let throw = Exception::throw(0.into());
    assert!(throw.flags.is_savetrace());
    assert!(throw.flags.is_thrown());
}

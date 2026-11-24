//! Audited libc owner for `prim_tty:setlocale/1`.
//!
//! OTP's `setlocale_nif` (`erts/emulator/nifs/common/prim_tty_nif.c`) calls
//! `setlocale(LC_CTYPE, "")` and reports whether `nl_langinfo(CODESET)` is
//! `"UTF-8"`. The answer depends on which locales the C library can load: a
//! named UTF-8 locale that is not installed makes `setlocale` fail, so the
//! environment variables alone cannot decide it.
//!
//! No safe wrapper exists. `nix` 0.31 and `rustix` 1 expose neither
//! `setlocale` nor `nl_langinfo`, and `std` has no locale API. Re-deriving the
//! C library's lookup (glibc's locale archive and `LC_CTYPE` files, other
//! platforms' equivalents) in safe code would only approximate it.
//!
//! As in OTP, this mutates the host process's `LC_CTYPE` locale, including
//! when an embedded VM opens a terminal. `setlocale` is not thread-safe, so
//! both calls run under one process-wide lock.
#![allow(unsafe_code)]

use std::ffi::CStr;
use std::sync::Mutex;

static LOCALE: Mutex<()> = Mutex::new(());

/// `setlocale(LC_CTYPE, "")`, then whether the codeset is `"UTF-8"`.
pub(crate) fn ctype_is_utf8() -> bool {
    let _serial = LOCALE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: both arguments are valid for the call: `LC_CTYPE` is a libc
    // category constant and `c""` is a static NUL-terminated string. The
    // returned pointer is only tested for NULL, never dereferenced.
    let selected = unsafe { libc::setlocale(libc::LC_CTYPE, c"".as_ptr()) };
    if selected.is_null() {
        return false;
    }
    // SAFETY: `CODESET` is a valid item. `nl_langinfo` returns a pointer to a
    // NUL-terminated string that stays valid until the next `nl_langinfo` or
    // `setlocale` call, which the lock above excludes while we read it.
    let codeset = unsafe { CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    codeset.to_bytes() == b"UTF-8"
}

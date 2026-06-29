//! Host libc `wcwidth(3)` for the `prim_tty:wcwidth/1` BIF.
//!
//! OTP's `prim_tty_nif.c::wcwidth_nif` calls the SYSTEM libc
//! `wcwidth((wchar_t)i)` directly: the column width comes from the host's
//! glibc character tables, not from any Erlang-side table. To byte-match the
//! SAME host's C BEAM, DREAM must call the SAME `wcwidth` -- the `unicode-width`
//! crate (UAX#11) is NOT a substitute: it disagrees with host glibc on, e.g.,
//! regional-indicator `U+1F1E6` and heavy-heart `U+2764` (width 1 in glibc, not
//! in `unicode-width`). No safe Rust wrapper exposes `wcwidth(3)`; `std` /
//! `socket2` / `rustix` have nothing for it. So this is **necessary-FFI unsafe**
//! per ADR 0021 (one audited module behind `#[allow(unsafe_code)]`), NOT
//! perf-unsafe (ADR 0009). The rest of the crate stays safe under
//! `unsafe_code = "deny"` (see `Cargo.toml`).
//!
//! ## Locale
//!
//! `wcwidth(3)` consults the process `LC_CTYPE` locale. In the default "C" /
//! "POSIX" locale glibc returns -1 (not_printable) for essentially every
//! non-ASCII codepoint. OTP's `setlocale_nif` calls `setlocale(LC_CTYPE, "")`
//! at `prim_tty:init/1` to activate the host's environment locale before any
//! `wcwidth` call. DREAM mirrors that exactly: [`wcwidth`] runs a one-time
//! `setlocale(LC_CTYPE, "")` guarded by a `Once` before the first lookup, so the
//! BIF observes the SAME locale -- and therefore the SAME widths -- that the
//! host's C BEAM does. On a host whose env points at an UNGENERATED UTF-8 locale
//! `setlocale("")` falls back to "C"; both DREAM and C BEAM then return
//! not_printable for non-ASCII, so they still agree byte-for-byte.
//!
//! OTP citation: `erts/emulator/nifs/common/prim_tty_nif.c::wcwidth_nif`
//! (`width = wcwidth((wchar_t)i); if (width == -1) return {error,not_printable}`)
//! and `setlocale_nif` (`setlocale(LC_CTYPE, "")`).
#![allow(unsafe_code)]

use std::sync::Once;

// The `libc` crate exposes `setlocale` / `nl_langinfo` but deliberately omits
// `wcwidth(3)`, so declare the one prototype we need. `c_int`-returning,
// `wchar_t`-taking, exactly as POSIX specifies and as OTP's `wcwidth_nif`
// calls it. Linked from the same libc the rest of the process uses.
unsafe extern "C" {
    #[link_name = "wcwidth"]
    fn c_wcwidth(c: libc::wchar_t) -> libc::c_int;
}

/// Run `setlocale(LC_CTYPE, "")` exactly once, mirroring OTP's `setlocale_nif`.
///
/// glibc `setlocale` mutates process-global locale state; calling it once
/// behind a `Once`, before any `wcwidth`, keeps it free of concurrent writes
/// (the only invariant POSIX requires for thread-safety). OTP performs the same
/// single early `setlocale(LC_CTYPE, "")` from a NIF while the VM is already
/// multi-threaded, so DREAM takes no risk OTP does not.
fn ensure_locale() {
    static LOCALE: Once = Once::new();
    LOCALE.call_once(|| {
        // SAFETY: `c""` is a 'static NUL-terminated empty string; `setlocale`
        // copies what it needs and returns a pointer we ignore. `LC_CTYPE` is a
        // valid category. No aliasing, no ownership transfer.
        unsafe {
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        }
    });
}

/// Host libc `wcwidth(cp)` in the OTP-faithful locale.
///
/// Returns the terminal column width: -1 (not printable), 0 (combining /
/// zero-width), 1 (single column), or 2 (wide). `cp` is passed straight to
/// `wcwidth((wchar_t)cp)` exactly as OTP's `wcwidth_nif` passes the
/// `enif_get_int` result -- no codepoint filtering, so surrogates / negatives /
/// out-of-range values cleanly return -1 the same way C BEAM does.
pub fn wcwidth(cp: i32) -> i32 {
    ensure_locale();
    // SAFETY: `wcwidth` is a pure table lookup over the active locale; it reads
    // no memory through `cp` (the arg is passed by value). `wchar_t` is `i32` on
    // the Unix targets DREAM builds for, so the cast is value-preserving.
    unsafe { c_wcwidth(cp as libc::wchar_t) }
}

/// Whether the active `LC_CTYPE` codeset is UTF-8 (after [`ensure_locale`]).
///
/// Mirrors OTP `setlocale_nif`'s `strcmp(nl_langinfo(CODESET), "UTF-8") == 0`
/// check. Used only by tests to pick the host-faithful expected widths: a host
/// with a generated UTF-8 locale yields the wide/combining tables; a "C"-locale
/// host yields not_printable for non-ASCII. Both regimes match the host's own
/// C BEAM, which is the property under test.
#[cfg(test)]
pub fn locale_is_utf8() -> bool {
    ensure_locale();
    // SAFETY: `nl_langinfo(CODESET)` returns a pointer to a static, NUL-
    // terminated, locale-owned string valid until the next locale change (none
    // happens here). We only read it.
    let codeset = unsafe { libc::nl_langinfo(libc::CODESET) };
    if codeset.is_null() {
        return false;
    }
    // SAFETY: non-null locale-owned C string per the contract above.
    let cs = unsafe { std::ffi::CStr::from_ptr(codeset) };
    cs.to_bytes().eq_ignore_ascii_case(b"UTF-8")
}

//! Host libc `wcwidth(3)` for the `prim_tty:wcwidth/1` BIF.
//!
//! OTP's `prim_tty:wcwidth_nif` calls the system libc `wcwidth((wchar_t)i)`
//! directly: the column width comes from the host's glibc character tables,
//! not from any Erlang-side table. To match the same host's C BEAM, DREAM must
//! call the same `wcwidth`. The `unicode-width` crate (UAX#11) is not a
//! substitute: it disagrees with host glibc on, for example, regional-indicator
//! `U+1F1E6` and heavy-heart `U+2764` (width 1 in glibc, not in
//! `unicode-width`). No safe Rust wrapper exposes `wcwidth(3)`; `std`,
//! `socket2`, and `rustix` have nothing for it. So this is narrowly scoped,
//! audited FFI isolated to this module behind `#[allow(unsafe_code)]`. The
//! rest of the crate stays safe under `unsafe_code = "deny"` (see
//! `Cargo.toml`); `zlib_deflate_ffi` and the selected `math_libm_ffi` are the
//! other modules that open it.
//!
//! ## Locale
//!
//! `wcwidth(3)` consults the process `LC_CTYPE` locale. In the default "C" or
//! "POSIX" locale glibc returns -1 (not printable) for essentially every
//! non-ASCII codepoint. OTP's `setlocale_nif` calls `setlocale(LC_CTYPE, "")`
//! at `prim_tty:init/1` to activate the host's environment locale before any
//! `wcwidth` call. DREAM initializes the locale before a width lookup and
//! refreshes it on each selected `prim_tty:setlocale/1`, as OTP does. One
//! mutex serializes locale changes with width and printability reads. On a
//! host whose env points at an ungenerated UTF-8 locale,
//! `setlocale("")` leaves the previous locale unchanged. On first initialization
//! that is "C", so both DREAM and C BEAM return not_printable for non-ASCII.
#![allow(unsafe_code)]

use std::sync::{Mutex, Once};

static LOCALE_GATE: Mutex<()> = Mutex::new(());
static INITIAL_LOCALE: Once = Once::new();

// The `libc` crate exposes `setlocale` / `nl_langinfo` but deliberately omits
// `wcwidth(3)`, so declare the one prototype we need. `c_int`-returning,
// `wchar_t`-taking, exactly as POSIX specifies and as OTP's `wcwidth_nif`
// calls it. Linked from the same libc the rest of the process uses.
unsafe extern "C" {
    #[link_name = "wcwidth"]
    fn c_wcwidth(c: libc::wchar_t) -> libc::c_int;
    #[link_name = "wcswidth"]
    fn c_wcswidth(chars: *const libc::wchar_t, len: libc::size_t) -> libc::c_int;
}

const _: [(); 4] = [(); std::mem::size_of::<libc::wchar_t>()];

/// Initialize LC_CTYPE before a width or printability lookup.
///
/// The explicit selected setlocale NIF calls [`refresh_locale`] at each boot
/// or reinit. This first-use path also covers direct width NIF calls.
fn ensure_locale() {
    INITIAL_LOCALE.call_once(|| {
        let _guard = LOCALE_GATE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        // SAFETY: `c""` is a 'static NUL-terminated empty string; `setlocale`
        // copies what it needs and returns a pointer we ignore. `LC_CTYPE` is a
        // valid category. No aliasing, no ownership transfer.
        unsafe {
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        }
    });
}

/// Re-read LC_CTYPE and report the successful UTF-8 locale selection.
pub fn refresh_locale() -> bool {
    ensure_locale();
    let _guard = LOCALE_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: the category and empty environment selection are valid, and
    // the locale gate excludes this crate's concurrent libc width readers.
    let locale = unsafe { libc::setlocale(libc::LC_CTYPE, c"".as_ptr()) };
    !locale.is_null() && locale_codeset_is_utf8()
}

/// Host libc `wcwidth(cp)` after the OTP-mirroring locale setup.
///
/// Returns the terminal column width: -1 (not printable), 0 (combining or
/// zero-width), 1 (single column), or 2 (wide). `cp` is passed straight to
/// `wcwidth((wchar_t)cp)` exactly as OTP's `wcwidth_nif` passes the
/// `enif_get_int` result: no codepoint filtering, so surrogates, negatives,
/// and out-of-range values cleanly return -1 the same way C BEAM does.
pub fn wcwidth(cp: i32) -> i32 {
    ensure_locale();
    let _guard = LOCALE_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: `wcwidth` is a pure table lookup over the active locale; it reads
    // no memory through `cp` (the arg is passed by value). `wchar_t` is `i32` on
    // the Unix targets DREAM builds for, so the cast is value-preserving.
    unsafe { c_wcwidth(cp as libc::wchar_t) }
}

/// Host libc `wcswidth` for one bounded native-wchar slice.
///
/// OTP's `prim_tty:wcswidth/1` NIF passes the byte iolist backing directly to
/// this C function after dividing its byte length by `sizeof(wchar_t)`.
pub fn wcswidth(chars: &[i32]) -> i32 {
    ensure_locale();
    let _guard = LOCALE_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: on DREAM's Unix targets `libc::wchar_t` is the asserted 32-bit
    // signed integer. The slice pointer and length remain valid for the call;
    // libc reads but does not retain the characters.
    unsafe { c_wcswidth(chars.as_ptr().cast(), chars.len()) }
}

/// Host libc byte printability under the same locale as OTP's terminal NIF.
///
/// OTP narrows an `enif_get_int` value to `char` before calling `isprint`.
/// Passing the resulting byte as an unsigned value keeps the C call defined
/// for high bytes while retaining the active locale's classification table.
pub fn isprint_byte(value: i32) -> bool {
    ensure_locale();
    let _guard = LOCALE_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: libc `isprint` accepts EOF or a value representable as an
    // unsigned char. This cast produces the latter for every input.
    unsafe { libc::isprint(i32::from(value as u8)) != 0 }
}

/// Whether the active `LC_CTYPE` codeset is UTF-8 (after [`ensure_locale`]).
///
/// Mirrors OTP `setlocale_nif`'s `strcmp(nl_langinfo(CODESET), "UTF-8") == 0`
/// check. Tests use it to pick the host-matching expected widths: a host
/// with a generated UTF-8 locale yields the wide and combining tables; a
/// "C"-locale host yields not_printable for non-ASCII. Both regimes match the
/// host's own C BEAM, which is the property under test.
#[cfg(test)]
pub fn locale_is_utf8() -> bool {
    ensure_locale();
    let _guard = LOCALE_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    locale_codeset_is_utf8()
}

// Both callers retain LOCALE_GATE while inspecting the locale-owned string.
fn locale_codeset_is_utf8() -> bool {
    // SAFETY: `nl_langinfo(CODESET)` returns a pointer to a static, NUL-
    // terminated, locale-owned string valid while the gate prevents a change.
    let codeset = unsafe { libc::nl_langinfo(libc::CODESET) };
    if codeset.is_null() {
        return false;
    }
    // SAFETY: non-null locale-owned C string per the contract above.
    let cs = unsafe { std::ffi::CStr::from_ptr(codeset) };
    cs.to_bytes() == b"UTF-8"
}

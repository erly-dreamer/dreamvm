//! The runtime filename-encoding override behind `file:native_name_encoding/0`.
//!
//! OTP resolves the filename encoding once at boot in
//! `erts_init_sys_common_misc` (`erts/emulator/sys/common/erl_sys_common_misc.c`)
//! from the user's `+fn{l,u,a}` request, falling back to a locale probe when no
//! request is made. `file:native_name_encoding/0` then reports the resolved
//! value (`latin1 | utf8`) -- see `file_native_name_encoding_0` in
//! `erts/emulator/beam/erl_unicode.c`.
//!
//! DREAM's BIFs are pure functions with no boot-config handle, so the resolved
//! encoding lives in a process-global the daemon sets at boot (mirroring how
//! ERTS keeps it in a single static). When the operator gives no `+fn*` flag
//! the override stays unset and the BIF falls back to the same locale probe OTP
//! uses for the auto (`+fna` / `ERL_FILENAME_UNKNOWN`) path.

use std::sync::atomic::{AtomicU8, Ordering};

/// The encoding `file:native_name_encoding/0` reports (`latin1 | utf8`).
///
/// This is the *resolved* value, not the raw request: OTP's auto (`+fna`)
/// request collapses to one of these at boot, so the override only ever carries
/// `Latin1` or `Utf8`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeNameEncoding {
    /// `latin1` -- the `+fnl` request, or an auto-detect on a non-UTF-8 locale.
    Latin1,
    /// `utf8` -- the `+fnu` request, or an auto-detect on a UTF-8 locale.
    Utf8,
}

// Process-global override. `0` = unset (no `+fn*` flag -> fall back to the
// locale probe, the OTP auto/default behaviour); `1` = latin1; `2` = utf8.
const UNSET: u8 = 0;
const LATIN1: u8 = 1;
const UTF8: u8 = 2;
static OVERRIDE: AtomicU8 = AtomicU8::new(UNSET);

/// Install the boot-resolved filename encoding (the `+fnl`/`+fnu` request, or
/// `+fna`/no-flag resolved to a concrete value).
///
/// Called once on the daemon boot path after the `+fn*` flag is parsed. Passing
/// `None` (no flag) leaves the override unset so `file:native_name_encoding/0`
/// falls back to the locale probe -- byte-identical to today's behaviour.
pub fn set_native_name_encoding(encoding: Option<NativeNameEncoding>) {
    let value = match encoding {
        None => UNSET,
        Some(NativeNameEncoding::Latin1) => LATIN1,
        Some(NativeNameEncoding::Utf8) => UTF8,
    };
    OVERRIDE.store(value, Ordering::Relaxed);
}

/// The encoding `file:native_name_encoding/0` should report.
///
/// Honours a boot-installed override; otherwise falls back to the locale probe
/// (the OTP auto/default path). Reading the override on every call -- rather
/// than caching at first call -- means a boot-time `set` wins regardless of
/// whether a BIF happened to fire during early boot.
pub(crate) fn resolve_native_name_encoding() -> NativeNameEncoding {
    match OVERRIDE.load(Ordering::Relaxed) {
        LATIN1 => NativeNameEncoding::Latin1,
        UTF8 => NativeNameEncoding::Utf8,
        _ => {
            if detect_utf8_filename_encoding() {
                NativeNameEncoding::Utf8
            } else {
                NativeNameEncoding::Latin1
            }
        }
    }
}

/// Detect whether the OS filename encoding is UTF-8 (the OTP auto path).
///
/// Checks `LC_ALL`, `LC_CTYPE`, and `LANG` in order (first non-empty wins).
/// Returns `true` if the value contains the substring `UTF-8` (case-sensitive,
/// matching OTP's `PRIMITIVE_UTF8_CHECK` branch in `erl_sys_common_misc.c`).
/// Returns `true` by default when no relevant variable is set (modern Linux
/// and macOS systems are UTF-8 unless explicitly configured otherwise).
fn detect_utf8_filename_encoding() -> bool {
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            return val.contains("UTF-8");
        }
    }
    // No locale variable set: modern Linux/macOS default to UTF-8 (matches
    // OTP's effective +fnu default on a typical Linux box).
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // These tests mutate the process-global override, so they must not run
    // concurrently with each other. A single test drives the full lifecycle to
    // keep the ordering deterministic without a mutex.
    #[test]
    fn override_lifecycle_latin1_utf8_and_clear() {
        // Latin1 override wins.
        set_native_name_encoding(Some(NativeNameEncoding::Latin1));
        assert_eq!(resolve_native_name_encoding(), NativeNameEncoding::Latin1);

        // Utf8 override wins.
        set_native_name_encoding(Some(NativeNameEncoding::Utf8));
        assert_eq!(resolve_native_name_encoding(), NativeNameEncoding::Utf8);

        // Unset -> falls back to the locale probe. On the CI/dev box the locale
        // is UTF-8 (or unset, which also defaults to utf8), so this resolves to
        // Utf8 -- the no-flag default that preserves today's behaviour.
        set_native_name_encoding(None);
        assert_eq!(resolve_native_name_encoding(), NativeNameEncoding::Utf8);
    }
}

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
/// OTP resolves the filename encoding in `erts_init_sys_common_misc` via
/// `setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)` (the `nl_langinfo` path,
/// not the `PRIMITIVE_UTF8_CHECK` env-var path, in the pre-built OTP binaries
/// we test against). The key property: the gate is whether the locale is
/// *actually installed* on the system, NOT merely whether `LANG` / `LC_*`
/// contains the string `"UTF-8"`. A named-but-uninstalled locale (e.g.
/// `LANG=en_US.UTF-8` with no locale data files) causes `setlocale` to fall
/// back to the C locale, `nl_langinfo(CODESET)` returns `ANSI_X3.4-1968`,
/// and OTP reports `latin1`. A simple env-var check would wrongly return `utf8`.
///
/// DREAM is `#![forbid(unsafe_code)]` and cannot call `setlocale`/`nl_langinfo`
/// directly. Instead it shells `locale charmap`, the POSIX utility that performs
/// the same glibc query (`setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)`) and
/// prints the active codeset. This matches the approach already used in
/// `dreamvm-cli`'s `host_locale_codeset_is_utf8` for the stdio-encoding probe.
///
/// Returns `false` (latin1 default) when `locale` is absent or the codeset is
/// not recognised as UTF-8 -- the conservative OTP value for the POSIX /
/// no-locale case. The OTP equivalent: `filename_encoding = ERL_FILENAME_LATIN1`
/// is the initial value before the locale probe (`erl_sys_common_misc.c:99`).
fn detect_utf8_filename_encoding() -> bool {
    let Ok(out) = std::process::Command::new("locale").arg("charmap").output() else {
        // `locale` not on PATH (e.g. a minimal musl container): default latin1.
        return false;
    };
    let codeset = String::from_utf8_lossy(&out.stdout);
    let codeset = codeset.trim().to_ascii_uppercase();
    // glibc reports `UTF-8`; be lenient about the hyphen for musl / macOS.
    codeset == "UTF-8" || codeset == "UTF8"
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

        // Unset -> falls back to the locale probe (locale charmap).
        // The result is system-dependent: on a machine with UTF-8 locale files
        // installed this is Utf8; on a machine with broken locale data (locale
        // files not installed despite LANG=en_US.UTF-8) this is Latin1.
        // We only assert that it returns one of the two valid values and does
        // not panic. The differential oracle in the integration test file
        // (`tests/native_name_encoding.rs`) compares against OTP directly.
        set_native_name_encoding(None);
        let result = resolve_native_name_encoding();
        assert!(
            result == NativeNameEncoding::Utf8 || result == NativeNameEncoding::Latin1,
            "auto-detect must return Latin1 or Utf8, got {result:?}"
        );
    }
}

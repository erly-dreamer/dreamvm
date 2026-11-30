//! The native filename encoding (`file:native_name_encoding/0`) that file BIFs and
//! `open_port/2` both use to turn a character-list name into OS bytes.

use dreamvm_resources::vm_settings::NativeNameEncoding;

/// The encoding `file:native_name_encoding/0` should report.
///
/// Honours a boot-installed override; otherwise falls back to the locale probe
/// (the OTP auto/default path). Reading the override on every call, rather than
/// caching at first call, means a boot-time `set` wins regardless of whether a
/// BIF happened to fire during early boot.
pub(crate) fn resolve_native_name_encoding() -> NativeNameEncoding {
    match dreamvm_resources::vm_settings::with_current_or_fallback(|s| s.native_name_encoding()) {
        Some(encoding) => encoding,
        None => {
            if detect_utf8_filename_encoding() {
                NativeNameEncoding::Utf8
            } else {
                NativeNameEncoding::Latin1
            }
        }
    }
}

/// Helper to detect whether locale variables indicate UTF-8 encoding.
///
/// Inspects `vars` in order, using the first non-empty value. If it contains
/// `"UTF-8"` (case-sensitive, matching OTP's `PRIMITIVE_UTF8_CHECK`), returns `true`;
/// if it is non-empty but does not contain `"UTF-8"`, returns `false`.
/// If all variables are unset or empty, falls back to `default_utf8`.
pub(crate) fn detect_utf8_from_locale_vars(vars: [Option<&str>; 3], default_utf8: bool) -> bool {
    for val in vars.into_iter().flatten() {
        if !val.is_empty() {
            return val.contains("UTF-8");
        }
    }
    default_utf8
}

/// Detect whether the OS filename encoding is UTF-8 (the OTP auto path).
///
/// Checks `LC_ALL`, `LC_CTYPE`, and `LANG` in order (first non-empty wins).
/// Returns `true` if the value contains the substring `UTF-8` (case-sensitive,
/// matching OTP's `PRIMITIVE_UTF8_CHECK` branch). When no relevant variable is set,
/// returns `true` on macOS/Windows/Android, and `false` on Linux/other Unix.
pub(crate) fn detect_utf8_filename_encoding() -> bool {
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_ctype = std::env::var("LC_CTYPE").ok();
    let lang = std::env::var("LANG").ok();
    let default_utf8 = cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "android"
    ));
    detect_utf8_from_locale_vars(
        [lc_all.as_deref(), lc_ctype.as_deref(), lang.as_deref()],
        default_utf8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_utf8_from_locale_vars_cases() {
        // First non-empty wins
        assert!(detect_utf8_from_locale_vars(
            [Some("en_US.UTF-8"), Some("C"), None],
            false
        ));
        assert!(!detect_utf8_from_locale_vars(
            [Some("C"), Some("en_US.UTF-8"), None],
            true
        ));
        // Empty strings are skipped
        assert!(detect_utf8_from_locale_vars(
            [Some(""), Some("sv_SE.UTF-8"), None],
            false
        ));
        assert!(!detect_utf8_from_locale_vars(
            [None, Some(""), Some("POSIX")],
            true
        ));
        // All unset or empty -> fallback to default_utf8
        assert!(detect_utf8_from_locale_vars([None, None, None], true));
        assert!(!detect_utf8_from_locale_vars([None, None, None], false));
        assert!(detect_utf8_from_locale_vars(
            [Some(""), Some(""), None],
            true
        ));
        assert!(!detect_utf8_from_locale_vars(
            [Some(""), None, Some("")],
            false
        ));
    }
}

//! The runtime filename-encoding override behind `file:native_name_encoding/0`.
//!
//! OTP resolves the filename encoding once at boot in `erts_init_sys_common_misc`
//! from the user's `+fn{l,u,a}` request, falling back to a locale probe when no
//! request is made. `file:native_name_encoding/0` then reports the resolved
//! value (`latin1 | utf8`) via `file_native_name_encoding_0`.
//!
//! Each VM owns the resolved policy in `VmSettings`. When the operator gives no
//! `+fn*` flag the override stays unset and the BIF falls back to the same
//! locale probe OTP uses for the auto (`+fna` / `ERL_FILENAME_UNKNOWN`) path.

/// The encoding `file:native_name_encoding/0` reports (`latin1 | utf8`).
///
/// This is the *resolved* value, not the raw request: OTP's auto (`+fna`)
/// request collapses to one of these at boot, so the override only ever carries
/// `Latin1` or `Utf8`.
pub use dreamvm_resources::vm_settings::NativeNameEncoding;

/// The `+fn{u,a}{w,i,e}` warning mode: how a filename that cannot be decoded
/// under the active encoding is surfaced by `file:list_dir/1`.
///
/// OTP bakes the request into an ERTS static at boot (`warning_type`); the
/// `prim_file:list_dir_convert/3` path then reads it via the `decode_path`
/// result: `warning` / `ignore` skip the entry (the former with an optional
/// `error_logger` warning), while `error` fails the whole call with
/// `{error, {no_translation, RawName}}`. `+fnl` carries no warning mode (latin-1
/// decodes every byte, so the channel never fires).
pub use dreamvm_resources::vm_settings::FilenameWarningMode;

/// Install the boot-resolved filename encoding (the `+fnl`/`+fnu` request, or
/// `+fna`/no-flag resolved to a concrete value).
///
/// This compatibility setter serves standalone callers and direct BIF tests;
/// the live daemon seeds its target scheduler's `VmSettings` explicitly.
/// Passing `None` leaves the override unset so
/// `file:native_name_encoding/0` falls back to the locale probe.
pub fn set_native_name_encoding(encoding: Option<NativeNameEncoding>) {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_native_name_encoding(encoding);
    });
}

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

/// Install the boot-resolved filename warning mode (the `+fn{u,a}{w,i,e}`
/// suffix). This compatibility setter serves standalone callers and direct BIF
/// tests; the live daemon seeds its target scheduler's `VmSettings`
/// explicitly. Passing `None` (no flag, or `+fnl`) restores the warn-and-skip
/// default.
pub fn set_filename_warning_mode(mode: Option<FilenameWarningMode>) {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_filename_warning_mode(mode);
    });
}

/// The warning mode `list_dir` should honour for an undecodable entry.
///
/// Unset (no flag / `+fnl`) resolves to [`FilenameWarningMode::Warning`], the
/// OTP default. Only `Error` changes the `list_dir` return; `Warning` and
/// `Ignore` both skip.
pub(crate) fn resolve_filename_warning_mode() -> FilenameWarningMode {
    dreamvm_resources::vm_settings::with_current_or_fallback(|s| s.filename_warning_mode())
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
fn detect_utf8_filename_encoding() -> bool {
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

    // Direct tests run without a scheduler and therefore use the compatibility
    // fallback settings instance.
    #[test]
    fn override_lifecycle_latin1_utf8_and_clear() {
        // Latin1 override wins.
        set_native_name_encoding(Some(NativeNameEncoding::Latin1));
        assert_eq!(resolve_native_name_encoding(), NativeNameEncoding::Latin1);

        // Utf8 override wins.
        set_native_name_encoding(Some(NativeNameEncoding::Utf8));
        assert_eq!(resolve_native_name_encoding(), NativeNameEncoding::Utf8);

        // Unset -> falls back to the locale probe.
        set_native_name_encoding(None);
        let expected = if detect_utf8_filename_encoding() {
            NativeNameEncoding::Utf8
        } else {
            NativeNameEncoding::Latin1
        };
        assert_eq!(resolve_native_name_encoding(), expected);
    }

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

    #[test]
    fn warning_mode_lifecycle_and_default() {
        set_filename_warning_mode(Some(FilenameWarningMode::Error));
        assert_eq!(resolve_filename_warning_mode(), FilenameWarningMode::Error);

        set_filename_warning_mode(Some(FilenameWarningMode::Ignore));
        assert_eq!(resolve_filename_warning_mode(), FilenameWarningMode::Ignore);

        set_filename_warning_mode(Some(FilenameWarningMode::Warning));
        assert_eq!(
            resolve_filename_warning_mode(),
            FilenameWarningMode::Warning
        );

        // Unset (no flag / +fnl) -> the OTP warn-and-skip default, NOT error.
        set_filename_warning_mode(None);
        assert_eq!(
            resolve_filename_warning_mode(),
            FilenameWarningMode::Warning
        );
    }
}

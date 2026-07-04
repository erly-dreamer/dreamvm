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

/// The `+fn{u,a}{w,i,e}` warning mode: how a filename that cannot be decoded
/// under the active encoding is surfaced by `file:list_dir/1`.
///
/// OTP bakes the request into an ERTS static at boot (`erl_init.c`
/// `warning_type`); `prim_file:list_dir_convert/3` (`prim_file.erl`) then reads
/// it via the `decode_path` result: `warning` / `ignore` skip the entry (the
/// former with an optional `error_logger` warning), while `error` fails the
/// whole call with `{error, {no_translation, RawName}}`. `+fnl` carries no
/// warning mode (latin-1 decodes every byte, so the channel never fires).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilenameWarningMode {
    /// `w` (default) -- skip the undecodable entry, optionally logging a
    /// warning. The OTP default. Same `list_dir` *return* as [`Ignore`].
    Warning,
    /// `i` -- silently skip the undecodable entry, no warning.
    Ignore,
    /// `e` -- fail the whole `list_dir` call with
    /// `{error, {no_translation, RawName}}` instead of skipping.
    Error,
}

// Process-global override. `0` = unset (no `+fn*` flag -> fall back to the
// locale probe, the OTP auto/default behaviour); `1` = latin1; `2` = utf8.
const UNSET: u8 = 0;
const LATIN1: u8 = 1;
const UTF8: u8 = 2;
static OVERRIDE: AtomicU8 = AtomicU8::new(UNSET);

// Process-global filename-warning-mode override (the `+fn{u,a}{w,i,e}` suffix).
// `0` = unset (no flag / `+fnl` / the OTP default) -> warn-and-skip return;
// `1` = warning; `2` = ignore; `3` = error. Unset and `warning` produce the
// same `list_dir` *return* (skip); only `error` diverges.
const WM_UNSET: u8 = 0;
const WM_WARNING: u8 = 1;
const WM_IGNORE: u8 = 2;
const WM_ERROR: u8 = 3;
static WARNING_MODE: AtomicU8 = AtomicU8::new(WM_UNSET);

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

/// Install the boot-resolved filename warning mode (the `+fn{u,a}{w,i,e}`
/// suffix). Called once on the daemon boot path after the `+fn*` flag is
/// parsed. Passing `None` (no flag, or `+fnl`) leaves the override unset so
/// `list_dir` keeps the warn-and-skip default -- byte-identical to today's
/// behaviour.
pub fn set_filename_warning_mode(mode: Option<FilenameWarningMode>) {
    let value = match mode {
        None => WM_UNSET,
        Some(FilenameWarningMode::Warning) => WM_WARNING,
        Some(FilenameWarningMode::Ignore) => WM_IGNORE,
        Some(FilenameWarningMode::Error) => WM_ERROR,
    };
    WARNING_MODE.store(value, Ordering::Relaxed);
}

/// The warning mode `list_dir` should honour for an undecodable entry.
///
/// Unset (no flag / `+fnl`) resolves to [`FilenameWarningMode::Warning`], the
/// OTP default. Only `Error` changes the `list_dir` return; `Warning` and
/// `Ignore` both skip.
pub(crate) fn resolve_filename_warning_mode() -> FilenameWarningMode {
    match WARNING_MODE.load(Ordering::Relaxed) {
        WM_IGNORE => FilenameWarningMode::Ignore,
        WM_ERROR => FilenameWarningMode::Error,
        // WM_WARNING and WM_UNSET both mean the OTP default (warn-and-skip).
        _ => FilenameWarningMode::Warning,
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

    // Warning-mode global lives in its own atomic; single serial lifecycle test.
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

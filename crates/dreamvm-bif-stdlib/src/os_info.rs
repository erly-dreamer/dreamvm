//! Host OS introspection shared by `os:version/0` and the
//! `erlang:system_info/1` keys `os_version` / `c_compiler_used`.
//!
//! `os:version/0` is defined in OTP as `erlang:system_info(os_version)`, so
//! the kernel-version triple is authored once here and consumed by
//! `core_bifs` for both `os:version/0` and `erlang:system_info(os_version)`.

/// Parse the leading integer of `s`, splitting on the first `.`.
///
/// Mirrors OTP's `get_number`:
/// - if the string does not start with a digit, return `(0, "")`;
/// - if there is a `.`, parse the run before it and advance past the dot;
/// - otherwise parse the leading digits (C `atoi` stops at the first
///   non-digit) and consume the rest.
///
/// Returns the parsed number and the remaining slice for the next call.
fn get_number(s: &str) -> (i64, &str) {
    if !s.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return (0, "");
    }
    match s.find('.') {
        Some(dot) => (atoi_prefix(&s[..dot]), &s[dot + 1..]),
        None => (atoi_prefix(s), ""),
    }
}

/// C `atoi`-style prefix parse: leading ASCII digits, stop at the first
/// non-digit. Returns 0 when there is no leading digit.
fn atoi_prefix(s: &str) -> i64 {
    let digit_len = s.bytes().take_while(u8::is_ascii_digit).count();
    s[..digit_len].parse().unwrap_or(0)
}

/// The host OS kernel version as `{Major, Minor, Release}`, derived from the
/// `uname` release string exactly as OTP's `os_version` does.
///
/// Mirrors OTP's `os_version`: three successive `get_number` calls over
/// `utsname.release` (e.g. `"7.0.12-arch1-1"` -> `(7, 0, 12)`; `atoi` stops
/// at the `-`). When a Unix release cannot be read every component is 0, as OTP's
/// `get_number` gives 0 for a non-numeric release string. A non-Unix target
/// currently always returns `(0, 0, 0)`: OTP's Windows build reports the native
/// major, minor and build numbers, which this does not query until a Windows
/// version provider is wired.
pub fn os_version_triple() -> (i64, i64, i64) {
    let release = uname_release().unwrap_or_default();
    let (major, rest) = get_number(&release);
    let (minor, rest) = get_number(rest);
    let (build, _) = get_number(rest);
    (major, minor, build)
}

/// The `uname -r` release string for the running kernel.
///
/// Linux exposes it via `/proc/sys/kernel/osrelease` without spawning a
/// process; elsewhere we fall back to the `uname -r` command (the BSDs /
/// macOS have no `/proc`). Returns `None` when the release cannot be
/// determined.
#[cfg(unix)]
fn uname_release() -> Option<String> {
    if let Ok(s) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let out = std::process::Command::new("uname")
        .arg("-r")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

#[cfg(not(unix))]
fn uname_release() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_number_splits_on_dots_like_otp() {
        // OTP get_number over "7.0.12-arch1-1": (7, "0.12-arch1-1"),
        // then (0, "12-arch1-1"), then (12, "") -- atoi stops at '-'.
        let (a, r1) = get_number("7.0.12-arch1-1");
        assert_eq!(a, 7);
        let (b, r2) = get_number(r1);
        assert_eq!(b, 0);
        let (c, _) = get_number(r2);
        assert_eq!(c, 12);
    }

    #[test]
    fn get_number_non_digit_is_zero() {
        assert_eq!(get_number("arch-1"), (0, ""));
    }

    #[test]
    fn os_version_triple_components_are_non_negative() {
        // Shape invariant: three non-negative integers on any host.
        let (a, b, c) = os_version_triple();
        assert!(a >= 0 && b >= 0 && c >= 0, "got {a}.{b}.{c}");
    }
}

//! Differential test for the standard_io / standard_error default *encoding*
//! under different process locales.
//!
//! OTP 29 decides the `-noshell` standard_io / standard_error default encoding
//! by probing the host's `LC_CTYPE` codeset via libc `setlocale(LC_CTYPE, "")`
//! then `nl_langinfo(CODESET)` (the `prim_tty:unicode/1` path). The decision
//! keys off whether the locale is *actually installed* (so `setlocale` succeeds
//! with a UTF-8 codeset), not merely whether the `LANG`/`LC_*` string contains
//! the text `UTF-8`. The resolved default per locale:
//!
//! - `C.UTF-8` (installed): UTF-8 codeset -> `unicode`
//! - `en_US.UTF-8` (NOT installed): `setlocale` falls back to C -> `latin1`
//! - `C` / `POSIX`: `ANSI_X3.4` codeset -> `latin1`
//! - unset: C codeset -> `latin1`
//!
//! Verified on OTP 29.0.1 (this box, no `+fnu`/`+fnl`), via
//! `io:getopts(standard_io)`: `LC_ALL=C.UTF-8` -> `unicode`; `LC_ALL=C` ->
//! `latin1`; `LC_ALL=en_US.UTF-8` (uninstalled) -> `latin1`.
//!
//! Under `unicode`, `io:format("~ts", [[16#E9]])` emits the real UTF-8 bytes
//! `c3 a9`; under `latin1` it down-codes to the single latin1 byte `e9`
//! (codepoints > 255 escape as `\x{HEX}`). DREAM hardcoded `latin1` in every
//! locale, so under a valid installed UTF-8 locale it emitted `e9` (or the
//! escape) where OTP emits the UTF-8 bytes -- a silent BEAM divergence for all
//! non-Latin1 output (CJK, accents, the Elixir compiler's box-drawing frames).
//!
//! These tests capture RAW BYTES and compare DREAM's stdout against OTP-29's on
//! the same `-noshell -eval` invocation, under an explicitly-set locale. The
//! installed-UTF-8-locale case skips when no UTF-8 locale is installed on the
//! host (CI minimal containers); the `C`/POSIX regression case always runs.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test, invoked as the `erl` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// Find an *installed* UTF-8 locale by parsing `locale -a`. OTP's `unicode`
/// default fires only when `setlocale(LC_CTYPE, "")` succeeds with a UTF-8
/// codeset, so the locale must be installed -- a named-but-uninstalled
/// `en_US.UTF-8` does NOT count. `C.UTF-8` / `C.utf8` is the portable choice
/// present on most modern glibc/musl systems; fall back to the first installed
/// `*.utf8` / `*.UTF-8` entry. Returns `None` when none is installed.
fn installed_utf8_locale() -> Option<String> {
    let out = Command::new("locale").arg("-a").output().ok()?;
    let listing = String::from_utf8_lossy(&out.stdout);
    let mut candidates: Vec<&str> = listing.lines().map(str::trim).collect();
    // Prefer the locale-independent C.UTF-8 / C.utf8 so the test does not depend
    // on a specific language being installed.
    candidates.sort_by_key(|l| {
        let lc = l.to_ascii_lowercase();
        if lc == "c.utf8" || lc == "c.utf-8" {
            0
        } else {
            1
        }
    });
    candidates
        .into_iter()
        .find(|l| {
            let lc = l.to_ascii_lowercase();
            lc.ends_with(".utf-8") || lc.ends_with(".utf8")
        })
        .map(str::to_owned)
}

/// Raw stdout bytes of OTP `erl -noshell -eval <expr>` under `locale`.
fn run_otp(otp_root: &Path, locale: &str, expr: &str) -> Vec<u8> {
    Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("LC_ALL", locale)
        .env("LANG", locale)
        .env_remove("LC_CTYPE")
        .output()
        .expect("spawn OTP erl")
        .stdout
}

/// Raw stdout bytes of `dream erl -noshell -eval <expr>` under `locale`.
fn run_dream(otp_root: &Path, locale: &str, expr: &str) -> Vec<u8> {
    Command::new(dream_bin())
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LC_ALL", locale)
        .env("LANG", locale)
        .env_remove("LC_CTYPE")
        .output()
        .expect("spawn dream erl")
        .stdout
}

/// Emits the encoding atom on one line, then the raw bytes of `[16#E9]` via
/// `~ts` (no trailing newline) so the comparison is exact.
const ENC_PROBE: &str = "io:format(\"~p\\n\", [proplists:get_value(encoding, io:getopts(standard_io))]), \
     io:format(\"~ts\", [[16#E9]]), halt(0).";

/// Under a valid *installed* UTF-8 locale, OTP's standard_io defaults to
/// `unicode` and `io:format("~ts", [[16#E9]])` emits the real UTF-8 bytes
/// `c3 a9`. DREAM must match -- it hardcoded `latin1` (emitting the single byte
/// `e9`), which is the divergence this guards. Fixed by the boot-time
/// `locale charmap` codeset probe + `set_stdio_default_encoding_unicode`.
#[test]
fn dream_installed_utf8_locale_stdio_defaults_to_unicode_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_installed_utf8_locale_stdio_defaults_to_unicode_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let Some(locale) = installed_utf8_locale() else {
        eprintln!(
            "skip: dream_installed_utf8_locale_stdio_defaults_to_unicode_like_otp requires an installed UTF-8 locale (none found via `locale -a`)"
        );
        return;
    };

    let otp_bytes = run_otp(&otp_root, &locale, ENC_PROBE);
    // Sanity: OTP reports `unicode` and emits UTF-8 `c3 a9` under the installed
    // UTF-8 locale. If this fails, the chosen locale was not actually treated as
    // UTF-8 by setlocale (skip rather than assert a false divergence).
    if otp_bytes != b"unicode\n\xc3\xa9".to_vec() {
        eprintln!(
            "skip: OTP did not report unicode under locale {locale:?} (got {otp_bytes:02x?}); \
             the host's setlocale may not treat it as UTF-8"
        );
        return;
    }

    let dream_bytes = run_dream(&otp_root, &locale, ENC_PROBE);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM standard_io default encoding diverged under installed UTF-8 locale {locale:?}: \
         dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (a valid installed UTF-8 locale must default standard_io to unicode and emit real \
          UTF-8 bytes for ~ts, not latin1 e9)"
    );
}

/// Under the `C` (POSIX) locale, OTP's standard_io stays `latin1` and
/// `io:format("~ts", [[16#E9]])` down-codes to the single latin1 byte `e9`.
/// DREAM already matches this (it hardcoded latin1); the test pins the
/// regression so the unicode-locale fix does not flip the POSIX case.
#[test]
fn dream_posix_locale_stdio_stays_latin1_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_posix_locale_stdio_stays_latin1_like_otp requires mise OTP 29.0.1");
        return;
    };

    let otp_bytes = run_otp(&otp_root, "C", ENC_PROBE);
    assert_eq!(
        otp_bytes,
        b"latin1\n\xe9".to_vec(),
        "sanity: OTP standard_io stays latin1 under C/POSIX and down-codes ~ts 16#E9 to byte e9"
    );

    let dream_bytes = run_dream(&otp_root, "C", ENC_PROBE);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM standard_io encoding diverged under C/POSIX locale: \
         dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (POSIX locale must keep standard_io latin1 -- the unicode-locale fix must not \
          regress this)"
    );
}

/// A named-but-uninstalled UTF-8 locale (`en_US.UTF-8` with no glibc data on a
/// `C.UTF-8`-only box) must NOT flip to unicode: `setlocale` fails and OTP keeps
/// `latin1`. This guards the precise gate -- substring-matching the `LANG`
/// string for "UTF-8" (the wrong, looser check) would wrongly flip here.
///
/// Skips when `en_US.UTF-8` happens to be installed on the host (then it is a
/// valid UTF-8 locale and the unicode default is correct, not a divergence).
#[test]
fn dream_uninstalled_utf8_locale_stays_latin1_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_uninstalled_utf8_locale_stays_latin1_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    // Only meaningful when en_US.UTF-8 is NOT installed; otherwise it is a real
    // UTF-8 locale and unicode is the correct (non-divergent) answer.
    if installed_utf8_locale()
        .iter()
        .any(|l| l.eq_ignore_ascii_case("en_US.UTF-8"))
    {
        eprintln!(
            "skip: dream_uninstalled_utf8_locale_stays_latin1_like_otp -- en_US.UTF-8 is installed here"
        );
        return;
    }

    let otp_bytes = run_otp(&otp_root, "en_US.UTF-8", ENC_PROBE);
    // Sanity: a named-but-uninstalled UTF-8 locale leaves OTP at latin1.
    if otp_bytes != b"latin1\n\xe9".to_vec() {
        eprintln!(
            "skip: en_US.UTF-8 appears installed on this host (OTP reported {otp_bytes:02x?}); \
             cannot exercise the uninstalled-locale gate"
        );
        return;
    }

    let dream_bytes = run_dream(&otp_root, "en_US.UTF-8", ENC_PROBE);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM flipped to unicode under a NAMED-but-UNINSTALLED UTF-8 locale: \
         dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (the gate must be setlocale-validated installation, not a LANG-string substring match)"
    );
}

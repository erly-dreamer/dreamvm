//! End-to-end tests of `file:native_name_encoding/0` honouring the
//! boot-installed `+fnl`/`+fnu`/`+fna` filename-encoding override.
//!
//! The BIF is exercised through `BIF_REGISTRY` (the real registered surface),
//! and the override is driven through the public `set_native_name_encoding`
//! API the daemon boot path calls. The override is a process-global, so the
//! whole precedence lifecycle runs inside a single serial test to keep the
//! ordering deterministic without a mutex.
//!
//! ## Differential oracle
//!
//! `otp_native_name_encoding()` probes the pinned OTP 29.0.1 binary directly
//! so the tests can assert DREAM matches OTP rather than hard-coding a value.
//! The auto-detect path must use `locale charmap` (same path OTP uses via
//! `setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)`) so that a named-but-
//! uninstalled locale (e.g. `LANG=en_US.UTF-8` with no locale files) returns
//! `latin1` rather than `utf8`.

use std::process::Command;

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry, NativeNameEncoding, set_native_name_encoding};
use dreamvm_error::BifReturn;
use dreamvm_term::ReprView;

/// What OTP 29.0.1 reports for `file:native_name_encoding/0` on this system.
///
/// Runs `erl -noshell -eval 'io:format("~p~n",[file:native_name_encoding()]),halt()'`
/// via `mise exec erlang --` to use the pinned toolchain. Returns `"utf8"` or
/// `"latin1"`; panics if the probe fails.
fn otp_native_name_encoding() -> String {
    let out = Command::new("mise")
        .args([
            "exec",
            "erlang",
            "--",
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~p~n\",[file:native_name_encoding()]),halt()",
        ])
        .output()
        .expect("mise exec erlang -- erl must be available");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let val = stdout.trim();
    assert!(
        val == "utf8" || val == "latin1",
        "unexpected OTP native_name_encoding output: {stdout:?}"
    );
    val.to_owned()
}

fn lookup(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

/// Drive `file:native_name_encoding/0` through the registry and return the
/// reported atom name as a `String`.
fn native_name_encoding() -> String {
    let bif = lookup("file", "native_name_encoding", 0);
    let reply = match (bif.func)(&[]).expect("native_name_encoding/0 must not raise") {
        BifReturn::Term(t) => t,
        _ => panic!("native_name_encoding/0 must return a Term"),
    };
    match reply.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

/// Differential: `file:native_name_encoding/0` with no `+fn*` flag must match
/// what OTP 29.0.1 reports on this system.
///
/// The auto-detect path must use `locale charmap` (which drives the same glibc
/// `setlocale(LC_CTYPE, "") + nl_langinfo(CODESET)` path OTP uses) rather than
/// checking env vars directly. On a system with broken locale files (e.g.
/// `LANG=en_US.UTF-8` but locale data not installed), `locale charmap` returns
/// `ANSI_X3.4-1968` and OTP returns `latin1`; an env-var check would wrongly
/// return `utf8`.
///
/// This test is the oracle: if it fails, DREAM's auto-detect diverges from OTP.
#[test]
fn auto_detect_matches_otp_on_this_system() {
    let expected = otp_native_name_encoding();
    set_native_name_encoding(None);
    assert_eq!(
        native_name_encoding(),
        expected,
        "DREAM auto-detect must match OTP 29.0.1 (no +fn* flag)"
    );
}

#[test]
fn native_name_encoding_honours_the_boot_override() {
    let otp_auto = otp_native_name_encoding();

    // (a) No flag (override unset) -> matches OTP auto-detect on this system.
    set_native_name_encoding(None);
    assert_eq!(
        native_name_encoding(),
        otp_auto,
        "no +fn* flag must report the same value OTP does on this system"
    );

    // (b) +fnl -> latin1.
    set_native_name_encoding(Some(NativeNameEncoding::Latin1));
    assert_eq!(native_name_encoding(), "latin1", "+fnl must report latin1");

    // (c) +fnu -> utf8.
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    assert_eq!(native_name_encoding(), "utf8", "+fnu must report utf8");

    // (d) +fna (Linux auto) resolves to the same value OTP reports; the daemon
    // resolves Auto to a concrete value before installing it.
    set_native_name_encoding(Some(if otp_auto == "utf8" {
        NativeNameEncoding::Utf8
    } else {
        NativeNameEncoding::Latin1
    }));
    assert_eq!(
        native_name_encoding(),
        otp_auto,
        "+fna must match OTP auto-detect on this system"
    );

    // (e) Precedence: an explicit override beats the auto-detect; clearing
    // restores the auto-detect default.
    set_native_name_encoding(Some(NativeNameEncoding::Latin1));
    assert_eq!(native_name_encoding(), "latin1");
    set_native_name_encoding(None);
    assert_eq!(
        native_name_encoding(),
        otp_auto,
        "clearing the override restores the auto-detect default"
    );
}

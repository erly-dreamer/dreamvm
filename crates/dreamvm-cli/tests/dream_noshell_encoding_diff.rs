//! Differential test for `-noshell` standard_io latin1 down-coding of `~ts`.
//!
//! Under `-noshell`, OTP's standard_io defaults to `{encoding, latin1}` and the
//! io server down-codes `~ts` output: a codepoint `C =< 255` is emitted as the
//! raw latin1 byte `C`; `C > 255` is emitted as the literal ASCII escape
//! `\x{HHHH}` (uppercase hex, no leading zeros). C BEAM source:
//! `lib/stdlib/src/io.erl` converts `~ts` to a UTF-8 binary before the io
//! server, and the latin1 io server applies the down-code.
//!
//! The bug this guards: `dream erl` hardcoded `args.shell = true`, which started
//! the interactive UTF-8 `user_drv` instead of the headless latin1
//! `dreamvm_user_io` server, so `~ts` printed UTF-8 (`[233]` -> `c3 a9`) where C
//! BEAM down-codes to latin1 (`e9`), and `[8364]` -> `e2 82 ac` where C BEAM
//! emits the 8-byte escape `\x{20AC}`.
//!
//! These tests capture RAW BYTES (not lossy UTF-8) and assert DREAM's stdout
//! bytes equal OTP-29's on the same `-noshell -eval` invocation. Skips when the
//! mise-pinned OTP is not installed (CI without `mise install`).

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

/// Raw stdout bytes of OTP `erl -noshell -eval <expr>`.
fn run_otp_noshell_eval(otp_root: &Path, expr: &str) -> Vec<u8> {
    let out = Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .output()
        .expect("spawn OTP erl");
    out.stdout
}

/// Raw stdout bytes of `dream erl -noshell -eval <expr>`.
fn run_dream_noshell_eval(otp_root: &Path, expr: &str) -> Vec<u8> {
    let out = Command::new(dream_bin())
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream erl");
    out.stdout
}

/// `~ts` with a latin1-range codepoint (233 = e-acute) down-codes to the bare
/// latin1 byte `0xE9` under `-noshell`, NOT the UTF-8 sequence `c3 a9`.
#[test]
fn dream_noshell_ts_latin1_range_downcodes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_noshell_ts_latin1_range_downcodes_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let expr = "io:format(\"~ts\",[[233]]), halt(0).";
    let otp_bytes = run_otp_noshell_eval(&otp_root, expr);
    assert_eq!(
        otp_bytes,
        vec![0xE9],
        "sanity: OTP -noshell ~ts down-codes 233 to latin1 byte e9"
    );
    let dream_bytes = run_dream_noshell_eval(&otp_root, expr);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM -noshell ~ts bytes diverged: dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (must down-code latin1-range codepoints to the bare latin1 byte, not UTF-8)"
    );
}

/// `~ts` with a codepoint above latin1 (8364 = euro sign) emits the literal
/// ASCII escape `\x{20AC}` (uppercase hex) under `-noshell`, NOT UTF-8.
#[test]
fn dream_noshell_ts_above_latin1_escapes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_noshell_ts_above_latin1_escapes_like_otp requires mise OTP 29.0.1");
        return;
    };
    let expr = "io:format(\"~ts\",[[8364]]), halt(0).";
    let otp_bytes = run_otp_noshell_eval(&otp_root, expr);
    assert_eq!(
        otp_bytes,
        b"\\x{20AC}".to_vec(),
        "sanity: OTP -noshell ~ts escapes 8364 as \\x{{20AC}}"
    );
    let dream_bytes = run_dream_noshell_eval(&otp_root, expr);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM -noshell ~ts bytes diverged: dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (codepoints > 255 must escape as \\x{{HHHH}} uppercase, not UTF-8)"
    );
}

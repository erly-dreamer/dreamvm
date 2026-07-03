//! NIF-5 zstd differential (ADR 0008).
//!
//! The `zstd:compress`/`decompress` BIFs are exercised through REAL bytecode
//! (the committed `zstd_probe.beam` calls `zstd:*`), so this proves native-BIF-
//! wins dispatch end to end, not the shim in isolation.
//!
//! ## The contract (a PRINCIPLED, KNOWN divergence -- see the crate doc)
//!
//! zstd frames are non-canonical, so `compress` output is NOT byte-compared to
//! OTP's. The differential is cross-impl ROUND-TRIP:
//! - DREAM round-trip: `decompress(compress(X)) == X`.
//! - `our_decompress(OTP_compress(X)) == X` -- DREAM reads OTP's frames
//!   (byte-EXACT, the strong half).
//! - `OTP_decompress(our_compress(X)) == X` -- OTP reads DREAM's frames.
//!
//! The cross-impl halves shell out to the `mise.toml`-pinned OTP `erl`; they
//! SKIP (not fail) when no OTP install is found, mirroring the other
//! `headless_with_otp` tests.

use std::path::PathBuf;
use std::process::Command;

use dreamvm_test::{Term, Vm};

/// Representative payloads: empty, tiny, highly-compressible, and binary-ish.
fn payloads() -> Vec<Vec<u8>> {
    vec![
        Vec::new(),
        b"x".to_vec(),
        b"the quick brown fox jumps over the lazy dog".repeat(32),
        (0u8..=255).cycle().take(4096).collect(),
        b"abcabcabcabcabcabc".repeat(100),
    ]
}

fn vm_with_probe() -> Option<Vm> {
    // zstd:* dispatch is native-BIF-wins over the loaded `zstd.beam`, so the
    // module must be present (as it is in any real system). headless_with_otp
    // makes OTP's zstd.beam resolvable; SKIP when no OTP install is found.
    let mut vm = Vm::headless_with_otp().ok()?;
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("zstd_probe"))
        .expect("zstd_probe.beam must load");
    Some(vm)
}

fn call_binary(vm: &Vm, function: &str, arg: &[u8]) -> Vec<u8> {
    vm.call("zstd_probe", function, &[Term::binary(arg.to_vec())])
        .unwrap_or_else(|e| panic!("zstd_probe:{function}/1 failed: {e:?}"))
        .as_binary()
        .expect("zstd_probe returns a binary")
        .to_vec()
}

/// DREAM round-trip: `decompress(compress(X)) == X` through real bytecode
/// calling the native BIFs.
#[test]
fn dream_round_trip_through_bytecode() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_round_trip_through_bytecode: no OTP (zstd.beam) available");
        return;
    };
    for data in payloads() {
        let back = call_binary(&vm, "roundtrip", &data);
        assert_eq!(back, data, "round-trip must reproduce {} bytes", data.len());
    }
}

/// `compress/2` (`#{compressionLevel => N}`) + `decompress/2` (`#{}`) round-trip
/// across libzstd's level range: `roundtrip2(Data, Level)` must reproduce Data
/// at every level (the compressed size varies; the decompressed bytes do not).
#[test]
fn dream_round_trip_across_levels() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_round_trip_across_levels: no OTP (zstd.beam) available");
        return;
    };
    let data = b"the quick brown fox jumps over the lazy dog".repeat(48);
    for level in [1i64, 3, 9, 19, -5] {
        let back = vm
            .call(
                "zstd_probe",
                "roundtrip2",
                &[Term::binary(data.clone()), Term::int(level)],
            )
            .unwrap_or_else(|e| panic!("roundtrip2 level {level} failed: {e:?}"))
            .as_binary()
            .expect("binary")
            .to_vec();
        assert_eq!(back, data, "compress/2 round-trip at level {level}");
    }
}

/// An unsupported compress option raises `error:notsup` (loud, not silent).
#[test]
fn dream_unsupported_compress_option_is_notsup() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_unsupported_compress_option_is_notsup: no OTP");
        return;
    };
    // `comp_windowlog` calls `zstd:compress(Bin, #{windowLog => 20})` -- a real
    // OTP option this first surface does not support -> `error:notsup`.
    let err = vm
        .call(
            "zstd_probe",
            "comp_windowlog",
            &[Term::binary(b"data".to_vec())],
        )
        .expect_err("unsupported option must raise");
    assert!(
        format!("{err:?}").contains("notsup"),
        "expected error:notsup, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Cross-impl halves (pinned OTP erl as the oracle; SKIP if absent)
// ---------------------------------------------------------------------------

fn pinned_erl() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let erl = PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1/bin/erl");
    erl.exists().then_some(erl)
}

/// Run `erl -eval EXPR`, where EXPR prints a base64 line via
/// `io:put_chars(base64:encode(Bin))`, and return the decoded bytes.
fn erl_eval_binary(erl: &std::path::Path, expr: &str) -> Vec<u8> {
    let out = Command::new(erl)
        .args(["-noshell", "-eval", expr, "-eval", "halt()."])
        .output()
        .expect("spawn erl");
    assert!(
        out.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let b64 = String::from_utf8(out.stdout).expect("erl utf8 output");
    use base64_decode as dec;
    dec::decode(b64.trim())
}

/// A binary literal in Erlang term syntax: `<<1,2,3>>`.
fn erl_binary_literal(bytes: &[u8]) -> String {
    let inner: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("<<{}>>", inner.join(","))
}

#[test]
fn dream_decompresses_otp_frames() {
    let Some(erl) = pinned_erl() else {
        eprintln!("SKIP dream_decompresses_otp_frames: no pinned OTP erl");
        return;
    };
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP: no OTP (zstd.beam) available");
        return;
    };
    for data in payloads() {
        // OTP compresses; DREAM must decompress to the original (byte-exact).
        let expr = format!(
            "io:put_chars(base64:encode(iolist_to_binary(zstd:compress({}))))",
            erl_binary_literal(&data)
        );
        let otp_frame = erl_eval_binary(&erl, &expr);
        let dream_back = call_binary(&vm, "decomp", &otp_frame);
        assert_eq!(
            dream_back,
            data,
            "DREAM must decompress OTP's {}-byte frame",
            data.len()
        );
    }
}

#[test]
fn otp_decompresses_dream_frames() {
    let Some(erl) = pinned_erl() else {
        eprintln!("SKIP otp_decompresses_dream_frames: no pinned OTP erl");
        return;
    };
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP: no OTP (zstd.beam) available");
        return;
    };
    for data in payloads() {
        // DREAM compresses; OTP must decompress to the original.
        let dream_frame = call_binary(&vm, "comp", &data);
        let expr = format!(
            "io:put_chars(base64:encode(iolist_to_binary(zstd:decompress({}))))",
            erl_binary_literal(&dream_frame)
        );
        let otp_back = erl_eval_binary(&erl, &expr);
        assert_eq!(
            otp_back,
            data,
            "OTP must decompress DREAM's {}-byte frame",
            data.len()
        );
    }
}

/// Minimal standard base64 decoder (no external dep): the erl oracle emits
/// standard-alphabet base64 with `=` padding.
mod base64_decode {
    pub fn decode(s: &str) -> Vec<u8> {
        fn val(c: u8) -> Option<u8> {
            match c {
                b'A'..=b'Z' => Some(c - b'A'),
                b'a'..=b'z' => Some(c - b'a' + 26),
                b'0'..=b'9' => Some(c - b'0' + 52),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            }
        }
        let mut out = Vec::new();
        let mut acc = 0u32;
        let mut bits = 0u32;
        for &c in s.as_bytes() {
            if c == b'=' {
                break;
            }
            let Some(v) = val(c) else { continue };
            acc = (acc << 6) | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }
}

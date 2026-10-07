//! Zstandard interoperability tests (ADR 0008).
//!
//! The committed `zstd_probe.beam` fixture calls `zstd:compress` and
//! `zstd:decompress`, exercising bytecode dispatch rather than a BIF shim in
//! isolation.
//!
//! ## Comparison contract
//!
//! Zstandard frames are not canonical, so compressed output is not
//! byte-compared with OTP's. The differential uses cross-implementation round
//! trips:
//! - DREAM round-trip: `decompress(compress(X)) == X`.
//! - `our_decompress(OTP_compress(X)) == X` -- DREAM reads OTP's frames
//!   exactly.
//! - `OTP_decompress(our_compress(X)) == X` -- OTP reads DREAM's frames.
//!
//! The cross-implementation halves use the OTP installation selected by
//! `DREAM_OTP_ROOT` or `erl` on `PATH`. They skip when neither is available;
//! release preflight supplies and verifies the workspace-pinned version.

use std::path::PathBuf;
use std::process::Command;

use dreamvm_test::{OwnedTerm, TestVmError, Vm, VmError};
use erly_etf::Term as EtfTerm;

fn uncaught(error: &TestVmError) -> &dreamvm_interp::OwnedUncaughtException {
    let TestVmError::Vm(VmError::CallError(error)) = error else {
        panic!("expected an uncaught BEAM exception: {error:?}")
    };
    let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error.as_ref() else {
        panic!("expected a detached BEAM exception: {error:?}")
    };
    exception
}

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test integer is portable")
}

fn binary(value: dreamvm_test::OwnedTerm) -> Vec<u8> {
    let portable = dreamvm_etf::owned_to_etf(value).expect("portable binary result");
    let EtfTerm::Binary(bytes) = &portable else {
        panic!("zstd probe did not return a binary");
    };
    bytes.clone()
}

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
    // module must be present (as it is in a standard OTP installation). with_otp
    // makes OTP's zstd.beam resolvable; SKIP when no OTP install is found.
    let mut vm = Vm::with_otp().ok()?;
    vm.load_beam(dreamvm_test_fixtures::fixture_bytes("zstd_probe"))
        .expect("zstd_probe.beam must load");
    Some(vm)
}

fn call_binary(vm: &Vm, function: &str, arg: &[u8]) -> Vec<u8> {
    binary(
        vm.call_etf("zstd_probe", function, &[EtfTerm::Binary(arg.to_vec())])
            .unwrap_or_else(|e| panic!("zstd_probe:{function}/1 failed: {e:?}")),
    )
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
        let back = binary(
            vm.call_etf(
                "zstd_probe",
                "roundtrip2",
                &[
                    EtfTerm::Binary(data.clone()),
                    EtfTerm::Integer(level as i32),
                ],
            )
            .unwrap_or_else(|e| panic!("roundtrip2 level {level} failed: {e:?}")),
        );
        assert_eq!(back, data, "compress/2 round-trip at level {level}");
    }
}

/// Advanced compress parameters (`windowLog`, `strategy`, `checksumFlag`,
/// `enableLongDistanceMatching`) are now supported -- previously `notsup`, they
/// now drive `set_compress_parameter_nif` and produce a valid frame.
#[test]
fn dream_advanced_compress_params_round_trip() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_advanced_compress_params_round_trip: no OTP");
        return;
    };
    let data = b"the quick brown fox jumps over the lazy dog".repeat(20);
    for func in ["comp_windowlog", "comp_advanced"] {
        let frame = call_binary(&vm, func, &data);
        let back = call_binary(&vm, "decomp", &frame);
        assert_eq!(back, data, "{func} must produce a decodable frame");
    }
}

/// Explicit streaming through `context/2` + `stream/2` + `flush/1` + `finish/2`
/// (the low-level surface the beam drives over DREAM's `*_stream_nif`), both
/// compress and decompress directions.
#[test]
fn dream_streaming_round_trip() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_streaming_round_trip: no OTP");
        return;
    };
    for data in payloads() {
        let back = call_binary(&vm, "stream_roundtrip", &data);
        assert_eq!(back, data, "streaming round-trip over {} bytes", data.len());
        // Streaming decompress of a one-shot frame.
        let frame = call_binary(&vm, "comp", &data);
        let sback = call_binary(&vm, "stream_decompress", &frame);
        assert_eq!(
            sback,
            data,
            "streaming decompress over {} bytes",
            data.len()
        );
    }
}

/// Dictionary compression/decompression, both through prepared `dict/0` objects
/// (`ref_*_dictionary_nif`) and a raw dictionary binary (`load_*_dictionary_nif`).
#[test]
fn dream_dictionary_round_trip() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_dictionary_round_trip: no OTP");
        return;
    };
    let dict = b"common-prefix-shared-across-records-".repeat(32);
    let data = b"common-prefix-shared-across-records-payload-42".to_vec();
    for func in ["dict_roundtrip", "dict_bin_roundtrip"] {
        let back = binary(
            vm.call_etf(
                "zstd_probe",
                func,
                &[EtfTerm::Binary(dict.clone()), EtfTerm::Binary(data.clone())],
            )
            .unwrap_or_else(|e| panic!("{func} failed: {e:?}")),
        );
        assert_eq!(back, data, "{func} must reproduce the payload");
    }
}

/// `get_parameter/2` reports the values verified against the OTP 29 oracle:
/// default `compressionLevel` = 3, a set level reads back, and a boolean flag
/// always reads back `false` (the OTP quirk DREAM matches -- see the crate doc).
#[test]
fn dream_get_parameter_matches_otp_29() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_get_parameter_matches_otp_29: no OTP");
        return;
    };
    let level_default = vm
        .call("zstd_probe", "default_level", &[])
        .expect("default");
    assert_eq!(
        level_default.as_portable_small(),
        Some(3),
        "default compressionLevel is 3"
    );

    let level_set = vm
        .call("zstd_probe", "set_get_level", &[small(15)])
        .expect("set_get_level");
    assert_eq!(
        level_set.as_portable_small(),
        Some(15),
        "a set level reads back"
    );

    // OTP 29 parity: get_parameter on a flag is always `false`, even after set.
    let checksum = vm
        .call(
            "zstd_probe",
            "set_get_checksum",
            &[OwnedTerm::portable_atom(erly_symbols::Atom::known("true"))],
        )
        .expect("set_get_checksum");
    assert_eq!(
        checksum.as_portable_atom().map(|atom| atom.as_str()),
        Some("false"),
        "OTP 29 get_parameter(flag) is always false"
    );

    // An unknown parameter key raises `error:{badarg, {invalid_key, _}}`.
    let err = vm
        .call("zstd_probe", "get_bad_param", &[])
        .expect_err("unknown param must raise");
    let exception = uncaught(&err);
    assert_eq!(exception.class(), dreamvm_error::Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(exception.reason().clone()).expect("decode original reason"),
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(erly_symbols::Atom::known("badarg")),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(erly_symbols::Atom::known("invalid_key")),
                EtfTerm::Atom(erly_symbols::Atom::known("no_such_param")),
            ]),
        ]),
    );
}

/// `get_frame_header/1` reports the OTP-verified fields, and `get_dict_id/1`
/// agrees across the frame / cdict / raw-dict routes.
#[test]
fn dream_frame_header_and_dict_id() {
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP dream_frame_header_and_dict_id: no OTP");
        return;
    };
    let data = b"header inspection payload".repeat(4);
    // A one-shot frame pledges the source size, so the header carries it.
    let frame = call_binary(&vm, "comp", &data);
    let content_size = vm
        .call_etf(
            "zstd_probe",
            "frame_content_size",
            &[EtfTerm::Binary(frame.clone())],
        )
        .unwrap_or_else(|error| {
            let exception = uncaught(&error);
            panic!(
                "frame_content_size raised: class={:?} reason={:?} stacktrace={:?}",
                exception.class(),
                dreamvm_etf::owned_to_etf(exception.reason().clone()),
                dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
            );
        });
    assert_eq!(
        content_size.as_portable_small(),
        Some(data.len() as i64),
        "frame content size matches the payload length"
    );
    // No dictionary -> dictID 0 on the frame (matches OTP).
    let fid = vm
        .call_etf("zstd_probe", "frame_dict_id", &[EtfTerm::Binary(frame)])
        .expect("frame_dict_id");
    assert_eq!(
        fid.as_portable_small(),
        Some(0),
        "no-dict frame has dictID 0"
    );

    // cdict / raw-dict dictID agree for the same dictionary bytes.
    let dict = b"common-prefix-shared-across-records-".repeat(32);
    let cid = vm
        .call_etf("zstd_probe", "cdict_id", &[EtfTerm::Binary(dict.clone())])
        .expect("cdict_id");
    let did = vm
        .call_etf("zstd_probe", "dict_dict_id", &[EtfTerm::Binary(dict)])
        .expect("dict_dict_id");
    assert_eq!(
        cid.as_portable_small(),
        did.as_portable_small(),
        "cdict and raw-dict dictID agree"
    );
}

// ---------------------------------------------------------------------------
// Cross-implementation halves (reference OTP erl; skip if absent)
// ---------------------------------------------------------------------------

fn reference_erl() -> Option<PathBuf> {
    let erl = dreamvm_test::otp_root().ok()?.join("bin/erl");
    erl.is_file().then_some(erl)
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
    let Some(erl) = reference_erl() else {
        eprintln!("SKIP dream_decompresses_otp_frames: no reference OTP erl");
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
    let Some(erl) = reference_erl() else {
        eprintln!("SKIP otp_decompresses_dream_frames: no reference OTP erl");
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

/// A DREAM frame produced by the explicit streaming path (`context`/`stream`/
/// `flush`/`finish`) must decompress under OTP 29 -- the streaming protocol
/// emits a standard, interoperable frame.
#[test]
fn otp_decompresses_dream_streaming_frames() {
    let Some(erl) = reference_erl() else {
        eprintln!("SKIP otp_decompresses_dream_streaming_frames: no reference OTP erl");
        return;
    };
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP: no OTP (zstd.beam) available");
        return;
    };
    for data in payloads() {
        let dream_frame = call_binary(&vm, "stream_compress", &data);
        let expr = format!(
            "io:put_chars(base64:encode(iolist_to_binary(zstd:decompress({}))))",
            erl_binary_literal(&dream_frame)
        );
        let otp_back = erl_eval_binary(&erl, &expr);
        assert_eq!(
            otp_back,
            data,
            "OTP must decompress DREAM's {}-byte streamed frame",
            data.len()
        );
    }
}

// ---------------------------------------------------------------------------
// Cross-tool interop with the standard `zstd` CLI (same libzstd 1.5.x)
// ---------------------------------------------------------------------------

fn zstd_cli() -> Option<PathBuf> {
    let p = PathBuf::from("/usr/bin/zstd");
    if p.exists() {
        return Some(p);
    }
    let p = PathBuf::from("/usr/sbin/zstd");
    p.exists().then_some(p)
}

/// Run the `zstd` CLI over stdin->stdout with `args`, returning stdout bytes.
fn zstd_cli_pipe(zstd: &std::path::Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut child = Command::new(zstd)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn zstd cli");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input)
        .expect("write zstd stdin");
    let out = child.wait_with_output().expect("zstd cli output");
    assert!(out.status.success(), "zstd cli failed");
    out.stdout
}

/// A DREAM frame decompresses under the `zstd` CLI, and a CLI-compressed frame
/// decompresses under DREAM -- full cross-tool interop on the wire format.
#[test]
fn dream_and_zstd_cli_interop() {
    let Some(zstd) = zstd_cli() else {
        eprintln!("SKIP dream_and_zstd_cli_interop: no zstd CLI");
        return;
    };
    let Some(vm) = vm_with_probe() else {
        eprintln!("SKIP: no OTP (zstd.beam) available");
        return;
    };
    for data in payloads() {
        // DREAM compresses -> `zstd -d` decompresses -> original.
        let dream_frame = call_binary(&vm, "comp", &data);
        let cli_back = zstd_cli_pipe(&zstd, &["-d", "-q", "-c"], &dream_frame);
        assert_eq!(cli_back, data, "zstd CLI must decode DREAM's frame");

        // `zstd` compresses -> DREAM decompresses -> original.
        let cli_frame = zstd_cli_pipe(&zstd, &["-q", "-c"], &data);
        let dream_back = call_binary(&vm, "decomp", &cli_frame);
        assert_eq!(dream_back, data, "DREAM must decode the zstd CLI's frame");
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

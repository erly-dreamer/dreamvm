//! VERIFY differential: `asn1` aligned + unaligned PER runtime vs pinned OTP.
//!
//! DREAM's ASN.1 BER path is already proven via the TLS certificate chain, but
//! the aligned/unaligned **PER** runtime (Packed Encoding Rules -- used by LTE/5G
//! signalling, LDAP-adjacent protocols, and any spec compiled with `per`/`uper`)
//! was unverified. The generated per-spec module plus the `asn1rt` runtime it
//! calls are pure Erlang -- no C NIF on the PER path -- so it is *expected* to
//! work, but nothing exercised it.
//!
//! ## Method
//!
//! The pinned OTP `asn1ct` compiles one small but representative spec
//! (`DreamPer.asn`: an `INTEGER` with a constrained range, `BOOLEAN`, a
//! `SIZE`-constrained `IA5String`, an `ENUMERATED`, a fixed-size `BIT STRING`,
//! and an `OPTIONAL SEQUENCE OF`) twice -- once with the `per` (aligned) backend
//! and once with `uper` (unaligned) -- into two output directories. Compilation
//! runs under OTP so both VMs load the *same* generated `.beam`; this isolates
//! the runtime, not the compiler.
//!
//! One escript then encodes a fixed value, prints the encoded bytes as hex,
//! decodes them back, and reports whether the round-trip reproduced the value.
//! It runs under both OTP `escript` and `dreamvm escript`, once per alignment
//! mode. The aligned and unaligned encodings differ from each other (a sanity
//! check that PER, not BER, is in force), and each must be byte-identical between
//! DREAM and OTP -- the encoded bytes, the round-trip flag, and the decoded term.
//!
//! If this PASSES, the aligned + unaligned PER runtime was already at parity. If
//! it FAILS, the gap is in DREAM's `asn1rt` runtime helpers (bit-level packing /
//! alignment), never the generated module.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempDir, result_lines, tempdir};

/// A small spec that exercises the PER bit-packing corners: a constrained
/// INTEGER (fixed-width field), BOOLEAN (single bit), SIZE-constrained
/// IA5String (length-determinant + 7-bit chars), ENUMERATED (index bits), a
/// fixed BIT STRING, and an OPTIONAL SEQUENCE OF (preamble bit + count).
const SPEC: &str = r#"DreamPer DEFINITIONS AUTOMATIC TAGS ::=
BEGIN
  Color ::= ENUMERATED { red(0), green(1), blue(2) }

  Msg ::= SEQUENCE {
    id        INTEGER (0..65535),
    active    BOOLEAN,
    name      IA5String (SIZE(1..16)),
    color     Color,
    flags     BIT STRING (SIZE(4)),
    tags      SEQUENCE OF INTEGER (0..255) OPTIONAL
  }
END
"#;

/// Encode a fixed value, print its hex, decode it, print whether the round-trip
/// reproduced the value and the decoded term. `main([Mode, Dir])`: `Mode` tags
/// the output rows; `Dir` is the code path holding the generated `DreamPer`.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Mode, Dir]) ->
    code:add_patha(Dir),
    Val = {'Msg', 4660, true, "dream", green, <<2#1011:4>>, [1, 42, 255]},
    {ok, Enc} = 'DreamPer':encode('Msg', Val),
    Bin = iolist_to_binary(Enc),
    io:format("~s_enc|~s~n", [Mode, hex(Bin)]),
    {ok, Dec} = 'DreamPer':decode('Msg', Bin),
    io:format("~s_roundtrip|~p~n", [Mode, Dec =:= Val]),
    io:format("~s_decoded|~p~n", [Mode, Dec]),
    halt(0).

hex(B) -> lists:flatten([io_lib:format("~2.16.0b", [X]) || <<X>> <= B]).
"#;

/// Compile the spec with the `asn1ct` backend `mode` (`per` | `uper`) into a
/// subdirectory of `work`, using the pinned OTP `erl` so both VMs later load the
/// same generated module. Returns the output directory.
fn compile_spec(otp_root: &Path, work: &Path, spec: &Path, mode: &str) -> std::path::PathBuf {
    let outdir = work.join(mode);
    std::fs::create_dir_all(&outdir).expect("create asn1 outdir");
    // `asn1ct:compile/2`'s programmatic form takes the encoding-rule atom
    // directly; it is unambiguous where the `erlc +per` shorthand can be
    // shadowed by a stale `.asn1db`.
    let eval = format!(
        "case asn1ct:compile(\"{}\", [{}, {{outdir, \"{}\"}}]) of \
           ok -> halt(0); Err -> io:format(\"compile_error|~p~n\", [Err]), halt(1) end.",
        spec.display(),
        mode,
        outdir.display()
    );
    let st = Command::new(support::tool_bin(otp_root, "erl"))
        .args(["-noshell", "-eval", &eval])
        .env("LANG", "C.UTF-8")
        .status()
        .expect("spawn erl asn1ct:compile");
    assert!(st.success(), "asn1ct:compile({mode}) failed");
    assert!(
        outdir.join("DreamPer.beam").is_file(),
        "asn1ct:compile({mode}) produced no DreamPer.beam in {outdir:?}"
    );
    outdir
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// with `mode` and the generated-module `dir`, returning its `tag|value` lines.
fn run_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    mode: &str,
    dir: &Path,
    otp_root: &Path,
) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .arg(mode)
        .arg(dir)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn asn1 PER driver");
    result_lines(&String::from_utf8_lossy(&out.stdout))
}

/// The aligned (`per`) and unaligned (`uper`) PER runtime produce byte-identical
/// results on DREAM (`dreamvm escript`) and the pinned OTP (`escript`): the same
/// encoded bytes, the same successful round-trip, and the same decoded term, for
/// both alignment modes. OTP runs live as a sanity gate.
#[test]
#[ignore = "OTP-oracle subprocess; compiles ASN.1 via asn1ct; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_asn1_per_runtime_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_asn1_per_runtime_matches_otp requires mise-pinned OTP");
        return;
    };
    let work: TempDir = tempdir("asn1-per");
    let spec = work.join("DreamPer.asn");
    std::fs::write(&spec, SPEC).expect("write asn1 spec");
    let script = work.join("asn1per.escript");
    std::fs::write(&script, DRIVER).expect("write asn1 driver");

    let per_dir = compile_spec(&otp_root, &work, &spec, "per");
    let uper_dir = compile_spec(&otp_root, &work, &spec, "uper");

    let mut all_aligned_enc: Vec<String> = Vec::new();
    for (mode, dir) in [("per", &per_dir), ("uper", &uper_dir)] {
        let otp_lines = run_driver(
            &support::tool_bin(&otp_root, "escript"),
            &[],
            &script,
            mode,
            dir,
            &otp_root,
        );
        // Sanity: OTP must produce the three rows and a matching round-trip, or
        // the spec / compile is broken and the comparison is vacuous.
        assert_eq!(
            otp_lines.len(),
            3,
            "sanity: pinned OTP {mode} driver emitted {} lines, expected 3 -- output:\n{}",
            otp_lines.len(),
            otp_lines.join("\n")
        );
        assert_eq!(
            otp_lines[1],
            format!("{mode}_roundtrip|true"),
            "sanity: pinned OTP {mode} round-trip did not reproduce the value:\n{}",
            otp_lines.join("\n")
        );
        all_aligned_enc.push(otp_lines[0].clone());

        let dream_lines = run_driver(
            &support::dream_bin(),
            &["escript"],
            &script,
            mode,
            dir,
            &otp_root,
        );
        assert_eq!(
            dream_lines, otp_lines,
            "DREAM asn1 {mode} runtime diverged from the pinned OTP (a divergence is in \
             DREAM's asn1rt bit-packing / alignment, never the generated module)"
        );
    }

    // Cross-check that aligned and unaligned actually differ -- proof that PER
    // (not a BER fallback) was compiled and exercised on both sides.
    assert_ne!(
        all_aligned_enc[0], all_aligned_enc[1],
        "sanity: aligned and unaligned PER produced identical bytes -- the spec \
         did not compile to genuine PER:\n{}\n{}",
        all_aligned_enc[0], all_aligned_enc[1]
    );
}

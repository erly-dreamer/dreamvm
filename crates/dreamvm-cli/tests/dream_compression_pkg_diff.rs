//! Differential: the compression surfaces real workloads lean on -- `zstd`
//! (OTP 28+ stdlib module; DREAM ships a native Rust kernel) and `zlib`
//! (deflate / gzip) -- vs OTP 29.0.1.
//!
//! DREAM serves the `zstd` module's `compress` / `decompress` from
//! `dreamvm-bif-zstd` (the same native kernel that shadows the `ezstd` hex
//! package's NIF), and `zlib` from its native deflate. Both are checked two
//! ways: a round-trip (decompress . compress = identity) AND a SHA-256 of the
//! COMPRESSED bytes -- so this asserts DREAM does not merely produce *a* valid
//! stream but the *byte-identical* stream OTP's kernel produces at the same
//! level. A drifting frame header, dictionary, or level default would surface
//! as a compressed-SHA mismatch even when the round-trip still succeeds.
//!
//! The battery runs identically under OTP escript and `dreamvm escript`; the
//! `tag|value` projection must match line-for-line.

mod support;
use support::{mise_otp_root, result_lines, run_dream_escript, run_otp_escript};

const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Data = iolist_to_binary([binary:copy(<<"DREAM compression payload; the quick brown fox. ">>, 64),
                             lists:seq(0, 255)]),
    emit("input_sha", hex(crypto:hash(sha256, Data))),
    zstd(Data),
    zlib_deflate(Data),
    zlib_gzip(Data),
    ok.

emit(Tag, Val) -> io:format("~s|~s~n", [Tag, Val]).
hex(Bin) -> lists:flatten([io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin]).
b(X) -> iolist_to_binary(X).

%% zstd (native in DREAM; OTP stdlib zstd NIF as the oracle).
zstd(Data) ->
    C = b(zstd:compress(Data)),
    D = b(zstd:decompress(C)),
    emit("zstd_roundtrip", atom_to_list(D =:= Data)),
    emit("zstd_shrinks", atom_to_list(byte_size(C) < byte_size(Data))),
    emit("zstd_compressed_sha", hex(crypto:hash(sha256, C))).

%% zlib deflate (zlib:compress / uncompress -- a zlib-wrapped deflate stream).
zlib_deflate(Data) ->
    C = b(zlib:compress(Data)),
    emit("zlib_roundtrip", atom_to_list(b(zlib:uncompress(C)) =:= Data)),
    emit("zlib_compressed_sha", hex(crypto:hash(sha256, C))).

%% zlib gzip (the .gz framing HTTP content-encoding / Plug.Static use).
zlib_gzip(Data) ->
    Gz = b(zlib:gzip(Data)),
    emit("gzip_roundtrip", atom_to_list(b(zlib:gunzip(Gz)) =:= Data)),
    emit("gzip_compressed_sha", hex(crypto:hash(sha256, Gz))).
"##;

/// `zstd` and `zlib` (deflate + gzip) round-trip cleanly AND produce
/// byte-identical compressed output on DREAM (native kernels) and OTP 29.0.1.
/// A divergence routes into `dreamvm-bif-zstd` / DREAM's native zlib.
#[test]
fn dream_compression_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_compression_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-compress-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir compression temp");
    let script = dir.join("compression_battery.escript");
    std::fs::write(&script, BATTERY).expect("write compression battery");

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    // Sanity gate: the oracle must round-trip everything (not error out) so the
    // compressed-SHA comparison is meaningful.
    assert!(
        otp.iter().any(|l| l == "zstd_roundtrip|true")
            && otp.iter().any(|l| l == "zlib_roundtrip|true")
            && otp.iter().any(|l| l == "gzip_roundtrip|true")
            && otp.iter().any(|l| l == "zstd_shrinks|true"),
        "OTP 29.0.1 compression oracle did not round-trip cleanly:\n{}",
        otp.join("\n")
    );

    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream, otp,
        "DREAM compression diverged from OTP 29.0.1 -- a compressed-SHA mismatch \
         means DREAM's native zstd/zlib kernel emits a different stream than \
         OTP's at the same level"
    );
}

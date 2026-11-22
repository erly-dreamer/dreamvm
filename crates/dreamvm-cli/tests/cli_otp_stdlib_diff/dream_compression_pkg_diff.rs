//! Differential: the compression surfaces real workloads lean on, `zstd`
//! (OTP 28+ stdlib module; DREAM ships a native Rust kernel) and `zlib`
//! (deflate, raw deflate, and gzip), against OTP 29.0.5.
//!
//! DREAM serves the `zstd` module's `compress` / `decompress` from
//! `dreamvm-bif-zstd` (the same native kernel that shadows the `ezstd` hex
//! package's NIF), and `zlib` through the pinned preloaded BEAM wrappers and
//! selected private NIFs. Both are checked two ways: a round-trip and a SHA-256
//! of the compressed bytes. This asserts the byte-identical stream OTP produces
//! at the same level. A drifting frame header, dictionary, or level default would surface
//! as a compressed-SHA mismatch even when the round-trip still succeeds.
//!
//! The battery runs identically under OTP escript and `dreamvm escript`; the
//! `tag|value` projection must match line for line.

#[allow(unused_imports)]
use crate::support;
use support::{otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir};

const BATTERY: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Data = iolist_to_binary([binary:copy(<<"DREAM compression payload; the quick brown fox. ">>, 64),
                             lists:seq(0, 255)]),
    emit("input_sha", hex(crypto:hash(sha256, Data))),
    zstd(Data),
    zlib_deflate(Data),
    zlib_gzip(Data),
    zlib_raw(Data),
    zlib_large(),
    zlib_params(),
    zlib_dictionary_window(),
    zlib_dictionary_stream(),
    zlib_memlevel(),
    zlib_wrapper_contracts(),
    emit("iolist_size", integer_to_list(iolist_size(lists:duplicate(200000, 1)))),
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

%% Raw deflate, as used by zip members.
zlib_raw(Data) ->
    Z = b(zlib:zip(Data)),
    emit("zip_roundtrip", atom_to_list(b(zlib:unzip(Z)) =:= Data)),
    emit("zip_compressed_sha", hex(crypto:hash(sha256, Z))).

%% Preserve public result shape and errors, rather than flattening the output.
zlib_wrapper_contracts() ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z),
    Deflated = zlib:deflate(Z, <<"hello">>, finish),
    true = is_list(Deflated),
    emit("deflate_term", hex(term_to_binary(Deflated))),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    {error, data_error} = UncompressError =
        failure(fun() -> zlib:uncompress(<<"gurka">>) end),
    emit("corrupt_uncompress", hex(term_to_binary(UncompressError))),
    {error, data_error} = UnzipError =
        failure(fun() -> zlib:unzip(<<"gurka">>) end),
    emit("corrupt_unzip", hex(term_to_binary(UnzipError))),
    I = zlib:open(),
    ok = zlib:inflateInit(I),
    {error, already_initialized} = InitError =
        failure(fun() -> zlib:inflateInit(I) end),
    emit("double_inflate_init", hex(term_to_binary(InitError))),
    ok = zlib:close(I),
    First = zlib:gzip(<<"first member">>),
    Second = zlib:gzip(<<"second member">>),
    Joined = zlib:gunzip(<<First/binary, Second/binary>>),
    <<"first membersecond member">> = Joined,
    emit("concatenated_gunzip", hex(Joined)).

failure(Fun) ->
    try Fun() of Value -> {unexpected_success, Value}
    catch Class:Reason -> {Class, Reason}
    end.

%% Deterministic high-entropy bytes cross a 64 KiB compressed-input boundary.
zlib_large() ->
    Data = iolist_to_binary([crypto:hash(sha256, integer_to_binary(N)) ||
                             N <- lists:seq(0, 4095)]),
    C = b(zlib:compress(Data)),
    Gz = b(zlib:gzip(Data)),
    Z = b(zlib:zip(Data)),
    emit("large_over_64k", atom_to_list(
        byte_size(Data) > 65536 andalso byte_size(C) > 65536 andalso
        byte_size(Gz) > 65536 andalso byte_size(Z) > 65536)),
    emit("large_zlib_roundtrip", atom_to_list(b(zlib:uncompress(C)) =:= Data)),
    emit("large_gzip_roundtrip", atom_to_list(b(zlib:gunzip(Gz)) =:= Data)),
    emit("large_zip_roundtrip", atom_to_list(b(zlib:unzip(Z)) =:= Data)),
    emit("large_zlib_sha", hex(crypto:hash(sha256, C))),
    emit("large_gzip_sha", hex(crypto:hash(sha256, Gz))),
    emit("large_zip_sha", hex(crypto:hash(sha256, Z))).

%% A parameter change must preserve one live deflate stream and its bytes.
zlib_params() ->
    First = binary:copy(<<"AAAABBBBCCCCDDDD">>, 256),
    Second = binary:copy(<<"abcdefghijklmnopqrstuvwxyz">>, 256),
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, best_compression),
    A = b(zlib:deflate(Z, First, sync)),
    ok = zlib:deflateParams(Z, best_speed, huffman_only),
    B = b(zlib:deflate(Z, Second, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    Compressed = <<A/binary, B/binary>>,
    emit("params_roundtrip", atom_to_list(
        zlib:uncompress(Compressed) =:= <<First/binary, Second/binary>>)),
    emit("params_compressed_sha", hex(crypto:hash(sha256, Compressed))).

%% inflateGetDictionary reads the live decoder window, not just a preset.
zlib_dictionary_window() ->
    Data = binary:copy(<<"dictionary-window-payload">>, 2000),
    Compressed = zlib:compress(Data),
    Z = zlib:open(),
    ok = zlib:inflateInit(Z),
    emit("inflate_dict_fresh", atom_to_list(zlib:inflateGetDictionary(Z) =:= <<>>)),
    Partial = b(zlib:inflate(Z, binary:part(Compressed, 0, 40))),
    Window = zlib:inflateGetDictionary(Z),
    emit("inflate_dict_partial", atom_to_list(
        byte_size(Partial) > 0 andalso Window =:= Partial)),
    emit("inflate_dict_sha", hex(crypto:hash(sha256, Window))),
    ok = zlib:close(Z).

%% Both private setters inspect nested iodata and retain one live stream.
zlib_dictionary_stream() ->
    Dictionary = [<<"dictionary-">>, "window-payload"],
    Plain = <<"hello dictionary-window-payload hello">>,
    Z = zlib:open(),
    ok = zlib:deflateInit(Z),
    Checksum = zlib:deflateSetDictionary(Z, Dictionary),
    Compressed = b(zlib:deflate(Z, Plain, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    I = zlib:open(),
    ok = zlib:inflateInit(I),
    {need_dictionary, Wanted, []} = zlib:safeInflate(I, Compressed),
    ok = zlib:inflateSetDictionary(I, Dictionary),
    Output = b(zlib:inflate(I, <<>>)),
    emit("dictionary_checksum", integer_to_list(Checksum)),
    emit("dictionary_roundtrip", atom_to_list(
        Checksum =:= Wanted andalso Output =:= Plain)),
    ok = zlib:close(I).

%% memLevel changes zlib's internal table and its observable stream bytes.
zlib_memlevel() ->
    Data = binary:copy(<<"Content-Type: application/json\r\n">>, 2800),
    Low = compress_memlevel(Data, 1),
    High = compress_memlevel(Data, 9),
    emit("memlevel_roundtrip", atom_to_list(
        zlib:uncompress(Low) =:= Data andalso
        zlib:uncompress(High) =:= Data)),
    emit("memlevel_distinct", atom_to_list(Low =/= High)),
    emit("memlevel_low_sha", hex(crypto:hash(sha256, Low))),
    emit("memlevel_high_sha", hex(crypto:hash(sha256, High))).

compress_memlevel(Data, MemLevel) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, default, deflated, 15, MemLevel, default),
    Bytes = b(zlib:deflate(Z, Data, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    Bytes.
"##;

/// `zstd` and `zlib` (zlib, raw deflate, and gzip) round-trip cleanly AND produce
/// byte-identical compressed output on DREAM (native kernels) and OTP 29.0.5.
/// A divergence routes into `dreamvm-bif-zstd` / DREAM's native zlib.
#[test]
fn dream_compression_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("compression");
    let script = dir.join("compression_battery.escript");
    std::fs::write(&script, BATTERY).expect("write compression battery");

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    // Sanity gate: the oracle must round-trip everything (not error out) so the
    // compressed-SHA comparison is meaningful.
    assert!(
        otp.iter().any(|l| l == "iolist_size|200000")
            && otp.iter().any(|l| l == "zstd_roundtrip|true")
            && otp.iter().any(|l| l == "zlib_roundtrip|true")
            && otp.iter().any(|l| l == "gzip_roundtrip|true")
            && otp.iter().any(|l| l == "zip_roundtrip|true")
            && otp.iter().any(|l| l == "large_over_64k|true")
            && otp.iter().any(|l| l == "large_zlib_roundtrip|true")
            && otp.iter().any(|l| l == "large_gzip_roundtrip|true")
            && otp.iter().any(|l| l == "large_zip_roundtrip|true")
            && otp.iter().any(|l| l == "params_roundtrip|true")
            && otp.iter().any(|l| l == "inflate_dict_fresh|true")
            && otp.iter().any(|l| l == "inflate_dict_partial|true")
            && otp.iter().any(|l| l == "dictionary_roundtrip|true")
            && otp.iter().any(|l| l == "memlevel_roundtrip|true")
            && otp.iter().any(|l| l == "memlevel_distinct|true")
            && otp.iter().any(|l| l == "zstd_shrinks|true"),
        "OTP 29.0.5 compression oracle did not round-trip cleanly:\n{}",
        otp.join("\n")
    );

    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));
    assert_eq!(
        dream, otp,
        "DREAM compression diverged from OTP 29.0.5: a compressed-SHA mismatch \
         means DREAM's native zstd/zlib kernel emits a different stream than \
         OTP's at the same level"
    );
}

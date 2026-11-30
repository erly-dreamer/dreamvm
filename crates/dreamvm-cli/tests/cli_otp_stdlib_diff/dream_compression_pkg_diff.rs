//! Differential: the compression surfaces real workloads lean on, `zstd`
//! (OTP 28+ stdlib module; DREAM ships a native Rust kernel) and `zlib`
//! (deflate, raw deflate, and gzip backed by pure-Rust `zlib-rs`), against
//! the pinned OTP.
//!
//! DREAM serves `zstd` from `dreamvm-bif-crypto` (`zstd` feature) and `zlib`
//! through the pinned preloaded BEAM wrappers and selected private NIFs in
//! `dreamvm-bif-stdlib` over safe `zlib-rs`. Because `zlib-rs` is an
//! independent RFC 1950/1951/1952 implementation, `zlib` assertions validate
//! observable contracts (round-trips, zlib CMF/FLG check bits, gzip header +
//! CRC32/ISIZE trailer, `Z_SYNC_FLUSH` markers, preset-dictionary Adler-32
//! checksums, error tuples, live decoder windows, and cross-VM
//! interoperability in both directions) while `zstd` also preserves exact
//! frame bytes across levels, parameters, streams and dictionaries, frame
//! headers, dictionary ids, parameter read-back, and its NIFs' argument
//! contracts: binaries that start at a bit offset, nested iodata, and the
//! order in which a closed context, a foreign caller, and a bad key or value
//! are reported.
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
    zstd_frames(Data),
    zstd_parameters(),
    zstd_contracts(Data),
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

%% DREAM and OTP link the same libzstd release, so a frame is byte-identical
%% for the same input and parameters, across one-shot, streamed and
%% dictionary compression; the header OTP reads back from a frame matches too.
zstd_frames(Data) ->
    Txt = binary:copy(<<"the quick brown fox jumps over the lazy dog ">>, 16),
    Blocks = binary:copy(list_to_binary(lists:seq(0, 255)), 2048),
    Frame = fun(Tag, In, Opts) ->
        F = b(zstd:compress(In, Opts)),
        emit(Tag, hex(crypto:hash(sha256, F))),
        F
    end,
    Frame("zstd_frame_empty", <<>>, #{}),
    Frame("zstd_frame_level_1", Txt, #{compressionLevel => 1}),
    Frame("zstd_frame_level_19", Txt, #{compressionLevel => 19}),
    Frame("zstd_frame_level_neg_5", Blocks, #{compressionLevel => -5}),
    Frame("zstd_frame_multiblock", Blocks, #{}),
    Frame("zstd_frame_ldm", Blocks, #{windowLog => 20, strategy => btultra2,
                                      enableLongDistanceMatching => true}),
    Checked = Frame("zstd_frame_checksum", Txt, #{checksumFlag => true}),
    {ok, Header} = zstd:get_frame_header(Checked),
    emit("zstd_frame_header", show(lists:sort(maps:to_list(Header)))),
    emit("zstd_frame_dict_id", show(zstd:get_dict_id(Checked))),
    {ok, C} = zstd:context(compress),
    {continue, S1} = zstd:stream(C, Txt),
    {done, S2} = zstd:finish(C, Data),
    emit("zstd_frame_streamed", hex(crypto:hash(sha256, b([S1, S2])))),
    {ok, CDict} = zstd:dict(compress, binary:part(Txt, 0, 200)),
    emit("zstd_frame_cdict", hex(crypto:hash(sha256, b(zstd:compress(Txt, #{dictionary => CDict}))))),
    emit("zstd_dict_id_content_only", show(zstd:get_dict_id(<<"common-prefix-shared-across-records-">>))),
    emit("zstd_dict_id_magic", show(zstd:get_dict_id(<<16#37, 16#A4, 16#30, 16#EC, 42:32/little, 1, 2, 3, 4>>))),
    emit("zstd_dict_id_empty", show(zstd:get_dict_id(<<>>))).

%% Parameter defaults and read-back, including OTP's boolean flags reading
%% back as false after they are set.
zstd_parameters() ->
    {ok, C} = zstd:context(compress),
    {ok, D} = zstd:context(decompress),
    %% Tags are lower case: the projection keeps only `[a-z0-9_]+` tags.
    Get = fun(Tag, Ctx, Key) ->
        emit(string:lowercase(Tag), show(run(fun() -> zstd:get_parameter(Ctx, Key) end)))
    end,
    [Get("zstd_cparam_default_" ++ atom_to_list(K), C, K)
     || K <- [compressionLevel, checksumFlag, strategy, windowLog]],
    Get("zstd_dparam_default_windowLogMax", D, windowLogMax),
    ok = zstd:set_parameter(C, compressionLevel, 15),
    ok = zstd:set_parameter(C, checksumFlag, true),
    ok = zstd:set_parameter(C, strategy, btopt),
    ok = zstd:set_parameter(D, windowLogMax, 25),
    [Get("zstd_cparam_set_" ++ atom_to_list(K), C, K)
     || K <- [compressionLevel, checksumFlag, strategy]],
    Get("zstd_dparam_set_windowLogMax", D, windowLogMax),
    Get("zstd_cparam_get_unknown", C, nonesuch),
    Get("zstd_dparam_get_unknown", D, compressionLevel).

%% Argument contracts of the zstd NIFs. A whole-byte binary that starts at a
%% bit offset inside its parent is a binary; context NIFs check the context
%% first (closed is badarg, then a foreign process raises
%% not_on_controlling_process) and then their other arguments in NIF order.
zstd_contracts(Data) ->
    U = shifted(Data),
    true = is_binary(U),
    Run = fun(Tag, F) -> emit(Tag, show(run(F))) end,
    Run("zstd_shifted_roundtrip", fun() -> b(zstd:decompress(zstd:compress(U))) =:= U end),
    Run("zstd_shifted_cdict", fun() -> element(1, zstd:dict(compress, U)) end),
    {ok, C} = zstd:context(compress),
    {ok, D} = zstd:context(decompress),
    Run("zstd_shifted_load_dict", fun() -> zstd:set_parameter(C, dictionary, [U, [[1], []] | U]) end),
    Run("zstd_bad_iodata_leaf_dict", fun() -> zstd:set_parameter(C, dictionary, [U, [foo]]) end),
    Run("zstd_shifted_stream", fun() -> element(1, zstd:stream(C, U)) end),
    Expanding = binary:copy(<<"01234567">>, 100000),
    ShiftedFrame = shifted(b(zstd:compress(Expanding))),
    Run("zstd_shifted_multichunk_stream",
        fun() -> {ok, D1} = zstd:context(decompress),
                 {continue, Rem, Out} = zstd:stream(D1, ShiftedFrame),
                 {byte_size(Rem), iolist_size(Out)} end),
    Run("zstd_shifted_multichunk_decompress", fun() -> b(zstd:decompress(ShiftedFrame)) =:= Expanding end),
    Run("zstd_dparam_atom_value", fun() -> zstd:set_parameter(D, windowLogMax, foo) end),
    Run("zstd_dparam_wide_value", fun() -> zstd:set_parameter(D, windowLogMax, 1 bsl 40) end),
    Run("zstd_dparam_bad_key_bad_value", fun() -> zstd:set_parameter(D, nonesuch, foo) end),
    Run("zstd_dparam_bad_key", fun() -> zstd:set_parameter(D, nonesuch, 1) end),
    Run("zstd_cparam_bad_key_bad_value", fun() -> zstd:set_parameter(C, nonesuch, [x]) end),
    Run("zstd_cparam_wide_value", fun() -> zstd:set_parameter(C, compressionLevel, 1 bsl 40) end),
    Run("zstd_foreign_bad_key", fun() -> elsewhere(fun() -> zstd:set_parameter(C, nonesuch, 1) end) end),
    Run("zstd_foreign_get_bad_key", fun() -> elsewhere(fun() -> zstd:get_parameter(C, nonesuch) end) end),
    Run("zstd_foreign_bad_dict", fun() -> elsewhere(fun() -> zstd:set_parameter(C, dictionary, [foo]) end) end),
    Run("zstd_foreign_dparam_bad_value", fun() -> elsewhere(fun() -> zstd:set_parameter(D, windowLogMax, foo) end) end),
    Run("zstd_foreign_stream", fun() -> elsewhere(fun() -> zstd:stream(C, <<"a">>) end) end),
    Run("zstd_foreign_reset", fun() -> elsewhere(fun() -> zstd:reset(C) end) end),
    Run("zstd_foreign_close", fun() -> elsewhere(fun() -> zstd:close(C) end) end),
    ok = zstd:close(C),
    Run("zstd_closed_set", fun() -> zstd:set_parameter(C, compressionLevel, 1) end),
    Run("zstd_closed_bad_key", fun() -> zstd:set_parameter(C, nonesuch, [x]) end),
    Run("zstd_closed_get_bad_key", fun() -> zstd:get_parameter(C, nonesuch) end),
    Run("zstd_closed_bad_dict", fun() -> zstd:set_parameter(C, dictionary, [foo]) end),
    Run("zstd_closed_stream", fun() -> zstd:stream(C, <<"a">>) end),
    Run("zstd_closed_reset", fun() -> zstd:reset(C) end),
    Run("zstd_closed_close", fun() -> zstd:close(C) end),
    Run("zstd_closed_foreign_set", fun() -> elsewhere(fun() -> zstd:set_parameter(C, compressionLevel, 1) end) end),
    Run("zstd_closed_foreign_bad_dict", fun() -> elsewhere(fun() -> zstd:set_parameter(C, dictionary, [foo]) end) end).

%% Bin as a sub-binary three bits into its parent.
shifted(Bin) ->
    <<_:3, Rest/binary>> = id(<<0:3, Bin/binary>>),
    Rest.

id(X) -> X.

run(F) ->
    try {ok, F()} catch Class:Reason -> {Class, Reason} end.

%% run(F) in a fresh process; a value it returns is passed through as is.
elsewhere(F) ->
    Self = self(),
    Pid = spawn(fun() -> Self ! {self(), run(F)} end),
    receive
        {Pid, {ok, Value}} -> Value;
        {Pid, {Class, Reason}} -> erlang:raise(Class, Reason, [])
    after 10000 -> error(elsewhere_timeout)
    end.

show(Term) -> lists:flatten(io_lib:format("~0p", [Term])).

%% zlib deflate (zlib:compress / uncompress -- a zlib-wrapped deflate stream).
zlib_deflate(Data) ->
    C = b(zlib:compress(Data)),
    <<CMF:8, FLG:8, _/binary>> = C,
    ValidHeader = (CMF band 16#0f) =:= 8 andalso (CMF bsr 4) =< 7 andalso ((CMF * 256 + FLG) rem 31) =:= 0,
    emit("zlib_header_valid", atom_to_list(ValidHeader)),
    emit("zlib_shrinks", atom_to_list(byte_size(C) < byte_size(Data))),
    emit("zlib_roundtrip", atom_to_list(b(zlib:uncompress(C)) =:= Data)).

%% zlib gzip (the .gz framing HTTP content-encoding / Plug.Static use).
zlib_gzip(Data) ->
    Gz = b(zlib:gzip(Data)),
    <<16#1f, 16#8b, 8, _/binary>> = Gz,
    <<Crc:32/little, ISize:32/little>> = binary:part(Gz, byte_size(Gz) - 8, 8),
    ExpectedCrc = erlang:crc32(Data),
    ExpectedISize = byte_size(Data) band 16#ffffffff,
    emit("gzip_framing_valid", atom_to_list(Crc =:= ExpectedCrc andalso ISize =:= ExpectedISize)),
    emit("gzip_roundtrip", atom_to_list(b(zlib:gunzip(Gz)) =:= Data)).

%% Raw deflate, as used by zip members.
zlib_raw(Data) ->
    Z = b(zlib:zip(Data)),
    emit("zip_shrinks", atom_to_list(byte_size(Z) < byte_size(Data))),
    emit("zip_roundtrip", atom_to_list(b(zlib:unzip(Z)) =:= Data)).

%% Preserve public result shape and errors, rather than flattening the output.
zlib_wrapper_contracts() ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z),
    Deflated = zlib:deflate(Z, <<"hello">>, finish),
    true = is_list(Deflated),
    emit("deflate_term_is_list", atom_to_list(is_list(Deflated))),
    emit("deflate_term_roundtrip", atom_to_list(b(zlib:uncompress(Deflated)) =:= <<"hello">>)),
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
    emit("large_zip_roundtrip", atom_to_list(b(zlib:unzip(Z)) =:= Data)).

%% A parameter change must preserve one live deflate stream and its bytes.
zlib_params() ->
    First = binary:copy(<<"AAAABBBBCCCCDDDD">>, 256),
    Second = binary:copy(<<"abcdefghijklmnopqrstuvwxyz">>, 256),
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, best_compression),
    A = b(zlib:deflate(Z, First, sync)),
    SyncSuffix = binary:part(A, byte_size(A) - 4, 4) =:= <<0, 0, 255, 255>>,
    ok = zlib:deflateParams(Z, best_speed, huffman_only),
    B = b(zlib:deflate(Z, Second, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    Compressed = <<A/binary, B/binary>>,
    emit("params_sync_marker", atom_to_list(SyncSuffix)),
    emit("params_roundtrip", atom_to_list(
        zlib:uncompress(Compressed) =:= <<First/binary, Second/binary>>)).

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
    emit("memlevel_distinct", atom_to_list(Low =/= High)).

compress_memlevel(Data, MemLevel) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, default, deflated, 15, MemLevel, default),
    Bytes = b(zlib:deflate(Z, Data, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    Bytes.
"##;

const CROSS_INTEROP: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(["compress"]) ->
    Data = iolist_to_binary([binary:copy(<<"DREAM cross-VM zlib interop. ">>, 128), lists:seq(0, 255)]),
    Z = base64:encode(zlib:compress(Data)),
    Gz = base64:encode(zlib:gzip(Data)),
    Raw = base64:encode(zlib:zip(Data)),
    Dict = <<"interop-preset-dict">>,
    ZD = zlib:open(),
    ok = zlib:deflateInit(ZD),
    _ = zlib:deflateSetDictionary(ZD, Dict),
    DictComp = base64:encode(iolist_to_binary(zlib:deflate(ZD, <<"interop-preset-dict payload">>, finish))),
    ok = zlib:deflateEnd(ZD),
    ok = zlib:close(ZD),
    io:format("z|~s~ngz|~s~nraw|~s~ndict|~s~n", [Z, Gz, Raw, DictComp]);
main(["verify", ZB64, GzB64, RawB64, DictB64]) ->
    Data = iolist_to_binary([binary:copy(<<"DREAM cross-VM zlib interop. ">>, 128), lists:seq(0, 255)]),
    true = zlib:uncompress(base64:decode(ZB64)) =:= Data,
    true = zlib:gunzip(base64:decode(GzB64)) =:= Data,
    true = zlib:unzip(base64:decode(RawB64)) =:= Data,
    Dict = <<"interop-preset-dict">>,
    I = zlib:open(),
    ok = zlib:inflateInit(I),
    {need_dictionary, _, []} = zlib:safeInflate(I, base64:decode(DictB64)),
    ok = zlib:inflateSetDictionary(I, Dict),
    Out = iolist_to_binary(zlib:inflate(I, <<>>)),
    ok = zlib:close(I),
    true = Out =:= <<"interop-preset-dict payload">>,
    io:format("cross_ok|true~n").
"##;

/// Key/value rows of one producer transcript; a repeated key is a failure, as a
/// later row would otherwise hide an earlier conflicting one.
fn parse_kv(lines: &[String]) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    for (k, v) in lines.iter().filter_map(|l| l.split_once('|')) {
        assert!(
            map.insert(k.to_owned(), v.to_owned()).is_none(),
            "producer printed key `{k}` more than once:\n{}",
            lines.join("\n")
        );
    }
    map
}

/// `zstd` and `zlib` (zlib, raw deflate, and gzip) match OTP observable semantics
/// and interoperate wire-for-wire in both directions (`OTP -> DREAM` and
/// `DREAM -> OTP`).
#[test]
fn dream_compression_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("compression");
    let script = dir.join("compression_battery.escript");
    std::fs::write(&script, BATTERY).expect("write compression battery");

    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    assert!(
        otp.iter().any(|l| l == "iolist_size|200000")
            && otp.iter().any(|l| l == "zstd_roundtrip|true")
            && otp.iter().any(|l| l == "zlib_header_valid|true")
            && otp.iter().any(|l| l == "zlib_roundtrip|true")
            && otp.iter().any(|l| l == "gzip_framing_valid|true")
            && otp.iter().any(|l| l == "gzip_roundtrip|true")
            && otp.iter().any(|l| l == "zip_roundtrip|true")
            && otp.iter().any(|l| l == "deflate_term_is_list|true")
            && otp.iter().any(|l| l == "deflate_term_roundtrip|true")
            && otp.iter().any(|l| l == "large_over_64k|true")
            && otp.iter().any(|l| l == "large_zlib_roundtrip|true")
            && otp.iter().any(|l| l == "large_gzip_roundtrip|true")
            && otp.iter().any(|l| l == "large_zip_roundtrip|true")
            && otp.iter().any(|l| l == "params_sync_marker|true")
            && otp.iter().any(|l| l == "params_roundtrip|true")
            && otp.iter().any(|l| l == "inflate_dict_fresh|true")
            && otp.iter().any(|l| l == "inflate_dict_partial|true")
            && otp.iter().any(|l| l == "dictionary_roundtrip|true")
            && otp.iter().any(|l| l == "memlevel_roundtrip|true")
            && otp.iter().any(|l| l == "memlevel_distinct|true")
            && otp.iter().any(|l| l == "zstd_shrinks|true"),
        "pinned OTP compression oracle did not round-trip cleanly:\n{}",
        otp.join("\n")
    );

    let dream = result_lines(&run_dream_escript(&otp_root, &script, &[]));
    assert_eq!(
        dream, otp,
        "DREAM compression diverged from pinned OTP observable behavior"
    );

    // Cross-VM wire interop: OTP compresses -> DREAM verifies, DREAM compresses -> OTP verifies.
    let interop = dir.join("compression_interop.escript");
    std::fs::write(&interop, CROSS_INTEROP).expect("write cross-VM interop escript");
    let otp_packed = parse_kv(&result_lines(&run_otp_escript(
        &otp_root,
        &interop,
        &["compress"],
    )));
    let dream_verify = result_lines(&run_dream_escript(
        &otp_root,
        &interop,
        &[
            "verify",
            &otp_packed["z"],
            &otp_packed["gz"],
            &otp_packed["raw"],
            &otp_packed["dict"],
        ],
    ));
    assert_eq!(dream_verify, vec!["cross_ok|true"]);

    let dream_packed = parse_kv(&result_lines(&run_dream_escript(
        &otp_root,
        &interop,
        &["compress"],
    )));
    let otp_verify = result_lines(&run_otp_escript(
        &otp_root,
        &interop,
        &[
            "verify",
            &dream_packed["z"],
            &dream_packed["gz"],
            &dream_packed["raw"],
            &dream_packed["dict"],
        ],
    ));
    assert_eq!(otp_verify, vec!["cross_ok|true"]);
}

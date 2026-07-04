%% NIF-5 zstd differential driver: exercises the native zstd NIF primitives
%% through REAL bytecode. DREAM implements only the low-level `-nifs([...])`
%% leaves; every function below runs OTP's own `zstd.beam` orchestration
%% (context/2, codec_loop, finish_1, stream/2, dict/2,3, get_dict_id/1,
%% get_frame_header/1) over DREAM's native primitives -- so this proves the
%% whole surface end to end, not a shim in isolation.
%%
%% Each function that yields a frame flattens with iolist_to_binary: zstd:compress
%% and the streaming outputs are iolists, so the driver's result is
%% representation-independent (the differential contract is the decoded bytes).
-module(zstd_probe).
-export([roundtrip/1, comp/1, decomp/1, roundtrip2/2, comp2/2, decomp2/1,
         comp_opts/2, comp_windowlog/1, comp_advanced/1,
         stream_compress/1, stream_roundtrip/1, stream_decompress/1,
         default_level/0, set_get_level/1, set_get_checksum/1, get_bad_param/0,
         dict_roundtrip/2, dict_bin_roundtrip/2,
         frame_dict_id/1, dict_dict_id/1, cdict_id/1,
         frame_header/1, frame_content_size/1, decomp_windowlogmax/1]).

%% --- one-shot (drives context/2 + codec_loop over the streaming NIF) ---

roundtrip(Bin) -> iolist_to_binary(zstd:decompress(zstd:compress(Bin))).
comp(Bin) -> iolist_to_binary(zstd:compress(Bin)).
decomp(Frame) -> iolist_to_binary(zstd:decompress(Frame)).

roundtrip2(Bin, Level) ->
    iolist_to_binary(zstd:decompress(zstd:compress(Bin, #{compressionLevel => Level}), #{})).
comp2(Bin, Level) -> iolist_to_binary(zstd:compress(Bin, #{compressionLevel => Level})).
decomp2(Frame) -> iolist_to_binary(zstd:decompress(Frame, #{})).

comp_opts(Bin, Opts) -> iolist_to_binary(zstd:compress(Bin, Opts)).

%% Advanced compression parameters (previously `notsup`; now supported). Params
%% affect ratio, not correctness, so the frame still round-trips.
comp_windowlog(Bin) -> iolist_to_binary(zstd:compress(Bin, #{windowLog => 20})).
comp_advanced(Bin) ->
    iolist_to_binary(zstd:compress(Bin,
        #{windowLog => 20, strategy => btopt, checksumFlag => true,
          enableLongDistanceMatching => true})).

%% --- explicit streaming via context/stream/flush/finish ---

%% Stream a whole binary through a compression context: stream (continue),
%% flush, then finish -- concatenated, a complete frame. Small payloads consume
%% in one output buffer, so stream/2 returns the 2-tuple form.
stream_compress(Bin) ->
    {ok, C} = zstd:context(compress),
    {continue, O1} = zstd:stream(C, Bin),
    {continue, O2} = zstd:flush(C),
    {done, O3} = zstd:finish(C, <<>>),
    iolist_to_binary([O1, O2, O3]).

stream_roundtrip(Bin) -> iolist_to_binary(zstd:decompress(stream_compress(Bin))).

%% Streaming decompress via a decompression context (stream then finish).
stream_decompress(Frame) ->
    {ok, D} = zstd:context(decompress),
    {continue, O1} = zstd:stream(D, Frame),
    {done, O2} = zstd:finish(D, <<>>),
    iolist_to_binary([O1, O2]).

%% --- parameters ---

default_level() ->
    {ok, C} = zstd:context(compress),
    zstd:get_parameter(C, compressionLevel).

set_get_level(Level) ->
    {ok, C} = zstd:context(compress),
    ok = zstd:set_parameter(C, compressionLevel, Level),
    zstd:get_parameter(C, compressionLevel).

set_get_checksum(Flag) ->
    {ok, C} = zstd:context(compress),
    ok = zstd:set_parameter(C, checksumFlag, Flag),
    zstd:get_parameter(C, checksumFlag).

%% An unknown parameter key: {badarg, {invalid_key, _}}.
get_bad_param() ->
    {ok, C} = zstd:context(compress),
    zstd:get_parameter(C, no_such_param).

%% --- dictionaries ---

%% Compress/decompress through prepared cdict/ddict objects (dict/2 + the
%% `#{dictionary => Dict}` param -> ref_*_dictionary_nif).
dict_roundtrip(Dict, Data) ->
    {ok, CDict} = zstd:dict(compress, Dict),
    {ok, DDict} = zstd:dict(decompress, Dict),
    Frame = zstd:compress(Data, #{dictionary => CDict}),
    iolist_to_binary(zstd:decompress(Frame, #{dictionary => DDict})).

%% Compress/decompress with a raw dictionary binary (-> load_*_dictionary_nif).
dict_bin_roundtrip(Dict, Data) ->
    Frame = zstd:compress(Data, #{dictionary => Dict}),
    iolist_to_binary(zstd:decompress(Frame, #{dictionary => Dict})).

frame_dict_id(Frame) -> zstd:get_dict_id(Frame).
dict_dict_id(Dict) -> zstd:get_dict_id(Dict).
cdict_id(Dict) ->
    {ok, CDict} = zstd:dict(compress, Dict),
    zstd:get_dict_id(CDict).

%% --- frame header ---

frame_header(Frame) ->
    {ok, H} = zstd:get_frame_header(Frame),
    H.

frame_content_size(Frame) ->
    {ok, H} = zstd:get_frame_header(Frame),
    maps:get(frameContentSize, H).

decomp_windowlogmax(Frame) ->
    iolist_to_binary(zstd:decompress(Frame, #{windowLogMax => 31})).

%% subsys_zlib: zlib one-shot + streaming compression for the perf rig.
%%
%% Each of `Iters` passes runs both the one-shot API (zlib:gzip/1) and the
%% streaming API (zlib:open + deflateInit/deflate/deflateEnd over `ChunkSize`
%% iodata chunks) over the same deterministic `Bytes`-long payload, then
%% gunzips the one-shot output back and uncompresses the streamed output,
%% folding a crc32 over each recovered plaintext.
%%
%% The gated answer is the SEMANTIC differential -- {Size, RoundTripCrc, StreamRoundTripCrc} --
%% which any conforming zlib reproduces byte-for-byte on the decompressed
%% side. The compressed byte lengths (OneShotSize, StreamSize) are returned
%% too but are advisory: two different libz builds can emit different
%% compressed bytes for identical input, so a size divergence is a note for
%% the rig, not a correctness failure.
-module(subsys_zlib).
-export([run/3]).

run(Bytes, ChunkSize, Iters) ->
    Data = payload(Bytes),
    Chunks = chunkify(Data, ChunkSize),
    {RtCrc, StreamRtCrc, OneShotSize, StreamSize} =
        loop(Iters, Data, Chunks, {0, 0, 0, 0}),
    {byte_size(Data), RtCrc, StreamRtCrc, OneShotSize, StreamSize}.

loop(0, _Data, _Chunks, Acc) ->
    Acc;
loop(N, Data, Chunks, _Acc) ->
    One = zlib:gzip(Data),
    Stream = stream_deflate(Chunks),
    RtCrc = erlang:crc32(zlib:gunzip(One)),
    StreamRtCrc = erlang:crc32(zlib:uncompress(Stream)),
    loop(N - 1, Data, Chunks,
         {RtCrc, StreamRtCrc, byte_size(One), byte_size(Stream)}).

stream_deflate(Chunks) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, default),
    Body = [zlib:deflate(Z, C) || C <- Chunks],
    Tail = zlib:deflate(Z, <<>>, finish),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    iolist_to_binary([Body, Tail]).

%% A moderately-compressible deterministic payload: a repeating 64-byte
%% pattern with per-block variation so the compressor has real work to do.
payload(Bytes) ->
    Block = list_to_binary([(X * 31 + 7) band 255 || X <- lists:seq(0, 63)]),
    Reps = (Bytes div 64) + 1,
    binary:part(binary:copy(Block, Reps), 0, Bytes).

chunkify(Bin, ChunkSize) ->
    chunkify(Bin, ChunkSize, []).

chunkify(<<>>, _ChunkSize, Acc) ->
    lists:reverse(Acc);
chunkify(Bin, ChunkSize, Acc) when byte_size(Bin) =< ChunkSize ->
    lists:reverse([Bin | Acc]);
chunkify(Bin, ChunkSize, Acc) ->
    <<Chunk:ChunkSize/binary, Rest/binary>> = Bin,
    chunkify(Rest, ChunkSize, [Chunk | Acc]).

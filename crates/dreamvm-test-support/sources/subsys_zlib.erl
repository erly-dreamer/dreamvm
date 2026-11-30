%% subsys_zlib: zlib one-shot + streaming compression for the perf rig.
%%
%% Each of `Iters` passes runs both the one-shot API (zlib:gzip/1) and the
%% streaming API (zlib:open + deflateInit/deflate/deflateEnd over `ChunkSize`
%% iodata chunks) over the same deterministic `Bytes`-long payload, then
%% gunzips the one-shot output back and uncompresses the streamed output.
%%
%% The answer is {Size, Crc} of the payload. Each pass checks that both
%% recoveries equal the payload, and raises otherwise. Compressed byte lengths
%% are deliberately not returned: two libz builds can emit different compressed
%% bytes for identical input, so they are not a correctness field.
-module(subsys_zlib).
-export([run/3]).

run(Bytes, ChunkSize, Iters) ->
    Data = payload(Bytes),
    Chunks = chunkify(Data, ChunkSize),
    ok = loop(Iters, Data, Chunks),
    {byte_size(Data), erlang:crc32(Data)}.

%% Every pass recovers exactly `Data` from both the one-shot and the streamed
%% compression, so a checksum collision cannot stand in for the plaintext.
loop(0, _Data, _Chunks) ->
    ok;
loop(N, Data, Chunks) ->
    One = zlib:gzip(Data),
    Stream = stream_deflate(Chunks),
    Data = zlib:gunzip(One),
    Data = zlib:uncompress(Stream),
    loop(N - 1, Data, Chunks).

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

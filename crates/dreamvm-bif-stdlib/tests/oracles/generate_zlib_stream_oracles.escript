#!/usr/bin/env escript
%% Regenerate the stateful zlib differential oracles from the pinned OTP.
-mode(compile).

main([]) ->
    Base = "crates/dreamvm-bif-stdlib/tests/oracles/",
    ok = file:write_file(
        Base ++ "zlib_inflate_boundary.txt",
        [boundary_header(), boundary_rows()]
    ),
    ok = file:write_file(
        Base ++ "zlib_inflate_reuse.txt",
        ["# Reused-stream inflate oracle (pinned OTP, raw -15)\n",
         "# Regenerate from the workspace root with: mise exec -- escript crates/dreamvm-bif-stdlib/tests/oracles/generate_zlib_stream_oracles.escript\n",
         inflate_reuse_rows()]
    ),
    ok = file:write_file(
        Base ++ "zlib_deflate_reuse.txt",
        ["# Reused-stream deflate input oracle (pinned OTP, raw -15, sync chunks)\n",
         "# Regenerate from the workspace root with: mise exec -- escript crates/dreamvm-bif-stdlib/tests/oracles/generate_zlib_stream_oracles.escript\n",
         deflate_reuse_rows()]
    ),
    ok = file:write_file(
        Base ++ "zlib_memlevel.txt",
        [memlevel_header(), memlevel_rows()]
    ).

memlevel_header() ->
    "# OTP deflate output per memLevel, for the zlib:deflateInit/6 MemLevel\n"
    "# differential. Each line: <mem_level> <otp_compressed_hex>.\n"
    "#\n"
    "# Produced by the mise-pinned OTP:\n"
    "#   zlib:deflateInit(Z, default, deflated, 15, MemLevel, default)\n"
    "#   zlib:deflate(Z, Orig, finish)\n"
    "# where Orig is the deterministic byte sequence the Rust test regenerates\n"
    "# (see memlevel_input/0 and its Rust twin).\n"
    "#\n"
    "# MemLevel selects zlib's internal hash-table size and therefore CHANGES\n"
    "# the compressed bytes -- it is not a hint. The rows below differ from one\n"
    "# another, which is exactly what makes them a proof that DREAM forwards the\n"
    "# caller's MemLevel rather than substituting the default 8.\n"
    "#\n"
    "# Regenerate from the workspace root with:\n"
    "#   mise exec -- escript crates/dreamvm-bif-stdlib/tests/oracles/generate_zlib_stream_oracles.escript\n".

memlevel_rows() ->
    Input = memlevel_input(),
    [io_lib:format("~B ~s~n", [Mem, hex(memlevel_deflate(Input, Mem))])
     || Mem <- lists:seq(1, 9)].

%% A moderately repetitive 40 KB input: large enough that the hash-table size
%% changes the match choices, small enough to keep the committed hex readable.
memlevel_input() ->
    binary:copy(<<"the quick brown fox jumps over the lazy dog 0123456789">>, 760).

memlevel_deflate(Input, MemLevel) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, default, deflated, 15, MemLevel, default),
    Output = iolist_to_binary(zlib:deflate(Z, Input, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    Output.

boundary_header() ->
    "# OTP raw-deflate oracle for zlib:inflate boundary-size differential test.\n"
    "#\n"
    "# Each line: <orig_size> <otp_compressed_hex>\n"
    "#\n"
    "# The compressed bytes are produced by the mise-pinned OTP:\n"
    "#   zlib:deflateInit(Z, default, deflated, -15, 8, default)  % raw deflate\n"
    "#   zlib:deflate(Z, Orig, finish)\n"
    "# where Orig is the deterministic byte sequence regenerated in the Rust test\n"
    "# (see gen_boundary_orig): byte[i] = ((i*1103515245 + 12345) >> 7) & 0xFF\n"
    "# for i in 1..=size.\n"
    "#\n"
    "# The test feeds the OTP-produced compressed bytes through DREAM's stateful\n"
    "# zlib:inflate (inflateInit2(-15) raw mode, the rebar3 zip:foldl shape) and\n"
    "# asserts the inflated output equals the regenerated original, byte-for-byte.\n"
    "# Sizes straddle the 4096-byte working-buffer boundary that exposed the old\n"
    "# output-truncation bug.\n"
    "#\n"
    "# Regenerate from the workspace root with:\n"
    "#   mise exec -- escript crates/dreamvm-bif-stdlib/tests/oracles/generate_zlib_stream_oracles.escript\n".

boundary_rows() ->
    [begin
         Input = boundary_input(Size),
         io_lib:format("~B ~s~n", [Size, hex(raw_deflate(Input))])
     end || Size <- [19, 4095, 4096, 4097, 5400, 100000, 1048576]].

inflate_reuse_rows() ->
    A = binary:copy(<<$a>>, 20000),
    B = binary:copy(<<$b>>, 16384),
    C = << <<(I rem 251)>> || I <- lists:seq(1, 12000) >>,
    CompressedA = raw_deflate(A),
    CompressedB = raw_deflate(B),
    CompressedC = raw_deflate(C),
    SplitAt = byte_size(CompressedA) div 2,
    <<SplitA:SplitAt/binary, SplitB/binary>> = CompressedA,
    SplitOutput = inflate_chunks([SplitA, SplitB]),
    [MemberA, MemberB, MemberC] = inflate_chunks_separately(
        [CompressedA, CompressedB, CompressedC]
    ),
    [row("split_in_a", SplitA),
     row("split_in_b", SplitB),
     row("split_out", SplitOutput),
     row("member_in", CompressedA),
     row("member_out", MemberA),
     row("member_in", CompressedB),
     row("member_out", MemberB),
     row("member_in", CompressedC),
     row("member_out", MemberC)].

deflate_reuse_rows() ->
    A = binary:copy(<<$x>>, 20000),
    B = binary:copy(<<$y>>, 16384),
    [row("in_a", A), row("in_b", B), row("expected", <<A/binary, B/binary>>)].

boundary_input(Size) ->
    << <<(((I * 1103515245 + 12345) bsr 7) band 16#ff)>>
       || I <- lists:seq(1, Size) >>.

raw_deflate(Input) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, default, deflated, -15, 8, default),
    Output = iolist_to_binary(zlib:deflate(Z, Input, finish)),
    ok = zlib:deflateEnd(Z),
    ok = zlib:close(Z),
    Output.

inflate_chunks(Chunks) ->
    iolist_to_binary(inflate_chunks_separately(Chunks)).

inflate_chunks_separately(Chunks) ->
    Z = zlib:open(),
    ok = zlib:inflateInit(Z, -15),
    Output = [iolist_to_binary(zlib:inflate(Z, Chunk)) || Chunk <- Chunks],
    ok = zlib:inflateEnd(Z),
    ok = zlib:close(Z),
    Output.

row(Key, Binary) ->
    io_lib:format("~s ~s~n", [Key, hex(Binary)]).

hex(Binary) ->
    [io_lib:format("~2.16.0b", [Byte]) || <<Byte>> <= Binary].

%% subsys_binparse: binary parse pipeline for the perf subsystem rig.
%%
%% Builds a deterministic `Bytes`-long binary once, then makes `Iters` passes
%% over it, each pass exercising two parse shapes:
%% a 32-bit-field walk via bit-syntax (the match-context
%% commit path) and binary:matches/split over a recurring separator byte.
%%
%% The source binary is a repeated 0..255 seed, so binary:matches(<<0>>) finds
%% exactly (Bytes + 255) div 256 separators -- a stable, checkable count. Answer
%% {Size, FieldSum, MatchCount, PartCount, PartBytes} is pure arithmetic over
%% the bytes, identical on any conforming VM.
-module(subsys_binparse).
-export([run/2]).

run(Bytes, Iters) ->
    Bin = mkbin(Bytes),
    {FieldSum, MatchCount, PartCount, PartBytes} = loop(Iters, Bin, {0, 0, 0, 0}),
    {byte_size(Bin), FieldSum, MatchCount, PartCount, PartBytes}.

loop(0, _Bin, Acc) ->
    Acc;
loop(N, Bin, _Acc) ->
    FieldSum = walk(Bin, 0),
    Matches = binary:matches(Bin, <<0>>),
    Parts = binary:split(Bin, <<0>>, [global]),
    PartBytes = lists:foldl(fun(P, A) -> A + byte_size(P) end, 0, Parts),
    loop(N - 1, Bin, {FieldSum, length(Matches), length(Parts), PartBytes}).

%% 32-bit big-endian field walk, each field summed mod 2^32.
walk(<<F:32, Rest/binary>>, Acc) ->
    walk(Rest, (Acc + F) band 16#FFFFFFFF);
walk(_Tail, Acc) ->
    Acc.

%% A cheap deterministic binary: the 0..255 seed repeated and cut to exactly
%% Bytes. One
%% binary:copy, so build cost stays negligible next to the Iters parse passes.
mkbin(Bytes) ->
    Seed = list_to_binary(lists:seq(0, 255)),
    Reps = (Bytes + 255) div 256,
    binary:part(binary:copy(Seed, Reps), 0, Bytes).

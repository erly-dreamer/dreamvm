%% Curated oracle input: binary.erl
%% Exercises c_binary, c_bitstr.
-module(binary).
-export([pack/1, unpack/1]).

pack(N) ->
    <<N:8>>.

unpack(<<N:8>>) ->
    N.

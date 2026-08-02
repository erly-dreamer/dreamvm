%% Public-MFA differential oracle for crypto metadata completeness.
%%
%% `supports/1` is the capability authority.  Build a sorted `{Algorithm,
%% InfoMap}` row for every advertised hash and cipher so the same committed
%% bytecode exposes missing metadata, wrong map shapes, and wrong values when
%% run on DREAM and the mise-pinned OTP 29.0.1 runtime.
%%
%% OTP 29.0.1 sources:
%%   lib/crypto/src/crypto.erl
%%   lib/crypto/c_src/hash.c
%%   lib/crypto/c_src/api_ng.c
-module(crypto_info_completeness).
-export([run/0, hashes/0, ciphers/0]).

run() ->
    {hashes(), ciphers()}.

hashes() ->
    lists:sort([{Algorithm, crypto:hash_info(Algorithm)}
                || Algorithm <- crypto:supports(hashs)]).

ciphers() ->
    lists:sort([{Algorithm, crypto:cipher_info(Algorithm)}
                || Algorithm <- crypto:supports(ciphers)]).

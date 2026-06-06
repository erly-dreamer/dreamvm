%% rand_pdict_drain -- exercises pending_pdict_writes drain at all call sites.
%%
%% `tail_uniform/0` performs a tail-call to `rand:uniform/0`. The interpreter
%% must drain the pending `rand_seed` write produced by `rand:uniform/0` even
%% though the call goes through `op_call_ext_only` (not `op_call_ext`).
%%
%% `get_seed/0` is a wrapper that calls `erlang:get/1` so the test can probe
%% the pdict state without a direct BIF call.
%%
%% OTP source: `rand.erl` `uniform_s/1`, `seed_put/1`.
-module(rand_pdict_drain).
-export([tail_uniform/0, get_seed/0, seed_default/0]).

%% Tail-call to rand:uniform/0. The BIF updates rand_state and pushes a
%% deferred (rand_seed, StateTuple) onto pending_pdict_writes. The
%% op_call_ext_only arm of the interpreter must drain that write so that
%% erlang:get(rand_seed) reflects the post-call state.
tail_uniform() ->
    rand:uniform().

%% Wrapper: read rand_seed from the process dictionary.
get_seed() ->
    erlang:get(rand_seed).

%% Seed with a fixed value so tests are deterministic.
seed_default() ->
    rand:seed(exsss, 42).

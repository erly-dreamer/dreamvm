%% on_load_ok -- fixture for on_load execution: success path.
%%
%% The -on_load(init/0) attribute causes the loader to run init/0
%% before making the module visible. init/0 writes to persistent_term
%% so the test can verify the side effect happened.
%%
%% OTP reference: beam_asm.erl:113-122, emu_load.c:1474-1478.
-module(on_load_ok).
-on_load(init/0).
-export([answer/0]).

init() ->
    persistent_term:put(on_load_ok_key, on_load_ran),
    ok.

answer() ->
    42.

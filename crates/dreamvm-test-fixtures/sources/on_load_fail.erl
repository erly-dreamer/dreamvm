%% on_load_fail -- fixture for on_load execution: failure path.
%%
%% The -on_load(init/0) attribute causes the loader to run init/0
%% before making the module visible. init/0 returns a non-ok value,
%% which causes the load to be rolled back (the module is removed
%% or the previous version is restored).
%%
%% OTP reference: code_server.erl:1360, erts_code_purger.erl:166.
-module(on_load_fail).
-on_load(init/0).
-export([answer/0]).

init() ->
    {error, init_failed}.

answer() ->
    42.

%% G1d minimum probe: invoke g1_supervisor_drv:init/1 callback directly.
%%
%% Bypasses supervisor/gen_server entirely; verifies the callback returns
%% the expected {ok, {SupFlags, ChildSpecs}} shape under DREAM.
-module(g1d_sup_probe).
-export([run/0]).

run() ->
    {ok, {_SupFlags, _ChildSpecs}} = g1_supervisor_drv:init([]),
    pass.

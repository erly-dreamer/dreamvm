%% OTP application callback whose start/2 deliberately returns a bad shape.
%%
%% `{ok, not_a_pid}` violates the application behaviour contract. The
%% application master must turn it into an application start error without
%% killing the process that requested the start.
%%
%% Mirrors OTP: application_master:init_loop/4 treats the start process's
%% {'EXIT', Pid, Reason} as {error, Reason} (application_master.erl:175); the
%% master traps exits in init/3 before init_loop (application_master.erl:124).
-module(b1b_badboot_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _StartArgs) ->
    %% Deliberately bad: not a pid. A real failing supervisor init would
    %% similarly fail to yield {ok, SupPid}.
    {ok, not_a_pid}.

stop(_State) ->
    ok.

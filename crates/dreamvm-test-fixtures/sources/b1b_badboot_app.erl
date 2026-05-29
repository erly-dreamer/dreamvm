%% B1b regression fixture: an OTP application callback whose start/2 returns a
%% bad shape ({ok, NotAPid}), exercising the crash-before-ack path of the
%% application_master protocol.
%%
%% In dreamvm_app_master, the master runs this callback, sees {ok, not_a_pid}
%% (not a real supervisor pid), and EXITs with {bad_return, ...} WITHOUT acking.
%% boot/4 traps exits, so the master's link death arrives as a
%% {'EXIT', Master, Reason} message and init_loop returns {error, Reason} --
%% the booting process survives and application:start yields {error, _} rather
%% than being killed by the propagated abnormal exit.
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

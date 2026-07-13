%% OTP application callback that starts a real supervisor.
%%
%% Unlike b1_simple_app (which returns {ok, self()} with no spawn), this
%% callback does `g1_supervisor_drv:start_link()` -> `supervisor:start_link/2` ->
%% `proc_lib:start_link/3`: it SPAWNS the supervisor process and BLOCKS in a
%% synchronous receive awaiting the supervisor's init ack. The fixture therefore
%% covers the ordinary OTP application-master park/resume path.
%%
%% OTP behaviour contract: start(Type, StartArgs) -> {ok, SupPid}.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/stdlib/src/supervisor.erl start_link/2
%%   ~/github/erlang/otp/lib/stdlib/src/proc_lib.erl start_link/3 (spawn + sync)
-module(b1b_sup_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _StartArgs) ->
    %% g1_supervisor_drv:start_link/0 -> supervisor:start_link/2: spawns the
    %% supervisor and blocks awaiting its init ack. Returns {ok, SupPid}.
    g1_supervisor_drv:start_link().

stop(_State) ->
    ok.

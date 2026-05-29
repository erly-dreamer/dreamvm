%% B1b acceptance fixture: an OTP application callback whose start/2 SPAWNS a
%% real supervisor that blocks-then-acks -- the spawn-and-synchronise shape B1
%% could not boot.
%%
%% Unlike b1_simple_app (which returns {ok, self()} with no spawn), this
%% callback does `g1_supervisor_drv:start_link()` -> `supervisor:start_link/2` ->
%% `proc_lib:start_link/3`: it SPAWNS the supervisor process and BLOCKS in a
%% synchronous receive awaiting the supervisor's init ack. Under B1's apply_fun
%% re-entry that blocking receive surfaced as an interpreter fault; under
%% B1b's application_master protocol the callback runs on a real scheduler
%% process and parks/resumes normally.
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

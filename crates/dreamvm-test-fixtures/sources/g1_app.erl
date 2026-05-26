%% G1 acceptance fixture: OTP application callback module.
%%
%% Used to verify:
%%   - Criteria 6: an OTP :application-shaped fixture loads, starts its
%%     supervisor tree, runs, stops cleanly.
%%
%% The application starts g1_supervisor as its top-level supervisor.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/kernel/src/application.erl (start/2, stop/1)
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%   Callback interface: start(Type, StartArgs) -> {ok, Pid}
%%                       stop(State) -> ok
-module(g1_app).
-behaviour(application).

-export([start/2, stop/1]).

start(_Type, _StartArgs) ->
    g1_supervisor:start_link().

stop(_State) ->
    ok.

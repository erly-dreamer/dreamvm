%% B1 fixture: a minimal OTP application callback whose start/2 returns
%% {ok, Pid} without a spawn-and-synchronise handshake.
%%
%% The full OTP supervisor boot (g1_app -> g1_supervisor -> supervisor.beam ->
%% proc_lib:start_link) blocks the callback in a synchronous receive waiting
%% for the spawned supervisor's init ack. The B1 application_controller runs
%% the callback via synchronous interpreter re-entry (apply_fun), which cannot
%% park-and-resume the calling process to let the spawned child run -- driving
%% that handshake needs the application-master-as-scheduler-process protocol
%% (see the dreamvm-application scope doc's deferral). This callback exercises
%% the parts B1 owns -- callback re-entry, {ok, Pid} parsing, started-app
%% recording -- without the spawn-and-sync the substrate cannot yet drive.
%%
%% OTP behaviour contract: start(Type, StartArgs) -> {ok, Pid}.
-module(b1_simple_app).
-behaviour(application).
-export([start/2, stop/1]).

start(_Type, _StartArgs) ->
    %% No supervisor spawn: return the calling (application-master) pid as the
    %% "top supervisor". A real app returns its top supervisor here; the shape
    %% {ok, Pid} is what the controller records.
    {ok, self()}.

stop(_State) ->
    ok.

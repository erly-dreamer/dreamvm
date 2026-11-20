%% BEAM-side contract for how a Rust typed service stops.
%%
%% The host-runtime test starts the service under Name; this bytecode
%% observes it only through stock OTP `gen_server` calls and monitors.
-module(typed_stop_contract).
-export([unknown_call/1, stop_reason/2]).

%% An unhandled request stops the server with {bad_call, Request}, the reason
%% both the caller's exit and the monitor see.
unknown_call(Name) ->
    Ref = erlang:monitor(process, Name),
    {'EXIT', {CallReason, {gen_server, call, _}}} =
        (catch gen_server:call(Name, not_a_request)),
    {CallReason, down(Ref)}.

%% A stop-with-reply keeps its full reason term.
stop_reason(Name, Request) ->
    Ref = erlang:monitor(process, Name),
    Reply = gen_server:call(Name, Request),
    {Reply, down(Ref)}.

down(Ref) ->
    receive
        {'DOWN', Ref, process, _, Reason} -> Reason
    after 1000 -> no_down
    end.

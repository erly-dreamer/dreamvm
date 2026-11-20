%% BEAM-side contract for how a Rust typed service stops.
%%
%% The host-runtime test starts the service under Name; this bytecode
%% observes it only through stock OTP `gen_server` calls and monitors.
-module(typed_stop_contract).
-behaviour(gen_server).
-export([unknown_call/1, stop_reason/2, stop_order/1, call_crash/2, start_reference/1]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).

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

%% A stop-with-reply runs terminate before it replies: gen_server.erl handles
%% {stop, Reason, Reply, State} with `try terminate(...) after reply(From,
%% Reply) end`. The server's terminate messages the caller, so the caller's
%% mailbox after the server's DOWN shows which went first.
stop_order(Name) ->
    Pid = whereis(Name),
    Ref = erlang:monitor(process, Pid),
    Tag = make_ref(),
    Pid ! {'$gen_call', {self(), Tag}, {finish, self()}},
    Down = receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 2000 -> no_down
    end,
    {Down, arrivals(Tag, [])}.

arrivals(Tag, Acc) ->
    receive
        {Tag, Reply} -> arrivals(Tag, [{reply, Reply} | Acc]);
        Other -> arrivals(Tag, [Other | Acc])
    after 0 -> lists:reverse(Acc)
    end.

%% A server that crashes inside handle_call fails the caller with
%% {Reason, {gen_server, call, _}} and its monitors see Reason.
call_crash(Name, Request) ->
    Ref = erlang:monitor(process, Name),
    {'EXIT', {CallReason, {gen_server, call, _}}} =
        (catch gen_server:call(Name, Request)),
    {CallReason, down(Ref)}.

%% The stock OTP server the Rust service is compared against.
start_reference(Name) ->
    {ok, _} = gen_server:start({local, Name}, ?MODULE, [], []),
    ok.

init([]) -> {ok, no_observer}.

handle_call({finish, Observer}, _From, _State) -> {stop, normal, stopped, Observer};
handle_call(explode, _From, _State) -> exit({rust_panic, <<"call callback panicked">>}).

handle_cast(_Msg, State) -> {noreply, State}.

terminate(_Reason, Observer) when is_pid(Observer) -> Observer ! terminated;
terminate(_Reason, _State) -> ok.

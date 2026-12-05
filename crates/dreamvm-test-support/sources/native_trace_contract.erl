%% BEAM-side tracer for Rust process homes.
%%
%% Each check traces Target with this process as the tracer, drives it through
%% the gen_server call protocol, and compares the trace messages it collects
%% with the events erl_trace.c emits for a BEAM process: `{trace, Pid,
%% 'receive', Msg}` when a message is queued, and `{trace, Pid, send, Msg, To}`
%% when the process sends. A check returns ok, or `{mismatch, Expected,
%% Actual}`.
%%
%% Target answers `{'$gen_call', From, {trace_req, N, Caller}}` by sending
%% `{before_reply, N}` to Caller and then replying N, and ignores every other
%% message. `oracle/0` runs the same checks against a stock OTP gen_server.
-module(native_trace_contract).
-behaviour(gen_server).
-export([receive_events/1, send_events/1, named_send_events/1, parked_receive/1, oracle/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2]).

%% Every message is traced as it is queued, in the order it was sent.
receive_events(Target) ->
    1 = erlang:trace(Target, true, ['receive', {tracer, self()}]),
    Target ! {note, 1},
    Target ! {note, 2},
    {First, 11} = call(Target, 11),
    Target ! {note, 3},
    {Second, 22} = call(Target, 22),
    1 = erlang:trace(Target, false, ['receive']),
    Self = self(),
    expect(Target, [{'receive', {note, 1}},
                    {'receive', {note, 2}},
                    {'receive', {'$gen_call', {Self, First}, {trace_req, 11, Self}}},
                    {'receive', {note, 3}},
                    {'receive', {'$gen_call', {Self, Second}, {trace_req, 22, Self}}}]).

%% Both messages are the target's own sends; the reply goes to the caller's
%% alias.
send_events(Target) ->
    1 = erlang:trace(Target, true, [send, {tracer, self()}]),
    {Tag, 42} = call(Target, 42),
    1 = erlang:trace(Target, false, [send]),
    [alias | Alias] = Tag,
    expect(Target, [{send, {before_reply, 42}, self()}, {send, {Tag, 42}, Alias}]).

%% A send to a registered name names the name, as erl_trace.c's send event
%% does for `Name ! Msg`.
named_send_events(Target) ->
    true = register(native_trace_checker, self()),
    1 = erlang:trace(Target, true, [send, {tracer, self()}]),
    {Tag, 7} = call(Target, 7, native_trace_checker),
    1 = erlang:trace(Target, false, [send]),
    true = unregister(native_trace_checker),
    [alias | Alias] = Tag,
    expect(Target, [{send, {before_reply, 7}, native_trace_checker},
                    {send, {Tag, 7}, Alias}]).

%% A message is traced when it is queued, even when Target is not receiving.
parked_receive(Target) ->
    1 = erlang:trace(Target, true, ['receive', {tracer, self()}]),
    Target ! unmatched,
    receive
        {trace, Target, 'receive', unmatched} -> ok
    after 5000 -> exit(parked_receive_not_traced)
    end,
    1 = erlang:trace(Target, false, ['receive']),
    expect(Target, []).

%% The OTP reference: the same checks against a gen_server and a process
%% blocked in a selective receive.
oracle() ->
    {ok, Server} = gen_server:start(?MODULE, [], []),
    Parked = spawn(fun() -> receive release -> ok end end),
    {receive_events(Server), send_events(Server), named_send_events(Server),
     parked_receive(Parked)}.

%% gen:do_call/4: a monitor alias tags the request. The target sends
%% {before_reply, N} before replying, so the reply cannot legitimately be
%% queued before the marker. One receive matches both messages: receive
%% consumes whichever matching message was queued first, so a reply-first
%% mailbox is rejected instead of accepted by a receive that only looked
%% for the reply. After the marker, await the reply. The send order itself
%% is pinned by send_events/1, whose traced send sequence carries it.
call(Target, N) ->
    call(Target, N, self()).

call(Target, N, Caller) ->
    Request = {trace_req, N, Caller},
    Mref = erlang:monitor(process, Target, [{alias, demonitor}]),
    Tag = [alias | Mref],
    erlang:send(Target, {'$gen_call', {self(), Tag}, Request}, [noconnect]),
    receive
        {before_reply, N} ->
            receive
                {Tag, Reply} ->
                    erlang:demonitor(Mref, [flush]),
                    {Tag, Reply};
                {'DOWN', Mref, _, _, Reason} -> exit(Reason)
            after 5000 -> exit({reply_timeout, Request})
            end;
        {Tag, _Reply} -> exit({reply_before_marker, N});
        {'DOWN', Mref, _, _, Reason} -> exit(Reason)
    after 5000 -> exit({call_timeout, Request})
    end.

expect(Target, Expected) ->
    Ref = erlang:trace_delivered(Target),
    receive
        {trace_delivered, Target, Ref} -> ok
    after 5000 -> exit(trace_not_delivered)
    end,
    case collect(Target) of
        Expected -> ok;
        Actual -> {mismatch, Expected, Actual}
    end.

collect(Target) ->
    receive
        {trace, Target, Event, Message} -> [{Event, Message} | collect(Target)];
        {trace, Target, Event, Message, To} -> [{Event, Message, To} | collect(Target)]
    after 0 -> []
    end.

init([]) -> {ok, []}.
handle_call({trace_req, N, Caller}, _From, State) ->
    Caller ! {before_reply, N},
    {reply, N, State}.
handle_cast(_, State) -> {noreply, State}.
handle_info(_, State) -> {noreply, State}.

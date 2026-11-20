%% os:set_signal/2 differential probe for dream_os_signal_diff.rs.
%%
%% `errors([Dir])` (via `erl -run os_signal_probe errors Dir`) records the
%% results and argument errors of os:set_signal/2 in Dir/errors and halts.
%%
%% `start([Dir])` handles SIGUSR1 and SIGUSR2, replaces kernel's
%% erl_signal_handler with this gen_event handler (kernel's handler halts the
%% node on SIGUSR1), and writes Dir/ready.
%%
%% Each event the handler receives is appended to Dir/events. The first
%% SIGUSR1 sets SIGUSR1 to `ignore`; SIGUSR2 then sets SIGUSR1 to `default`,
%% so the next SIGUSR1 terminates the node with the OS default action.
-module(os_signal_probe).
-behaviour(gen_event).

-export([errors/1, start/1]).
-export([init/1, handle_event/2, handle_call/2, handle_info/2,
         terminate/2, code_change/3]).

errors([Dir]) ->
    Errors = [set_signal_error(Signal, Option)
              || {Signal, Option} <- [{sigusr1, bogus}, {1, bogus},
                                      {sigint, handle}, {siginfo, handle},
                                      {sigkill, handle}, {"sigusr1", handle},
                                      {sigstop, handle}]],
    ok = file:write_file(filename:join(Dir, "errors"),
                         io_lib:format("~p.~n", [Errors])),
    halt().

start([Dir]) ->
    ok = os:set_signal(sigusr1, handle),
    ok = os:set_signal(sigusr2, handle),
    ok = gen_event:swap_handler(erl_signal_server,
                                {erl_signal_handler, []},
                                {?MODULE, filename:join(Dir, "events")}),
    ok = file:write_file(filename:join(Dir, "ready"), <<>>).

%% The result, or the exception with only the error_info of the top frame.
set_signal_error(Signal, Option) ->
    try os:set_signal(Signal, Option) of
        Result -> {Signal, Option, Result}
    catch
        Class:Reason:Stack ->
            [{os, set_signal, _, Info} | _] = Stack,
            {Signal, Option, Class, Reason, proplists:get_value(error_info, Info)}
    end.

init({Events, _OldHandlerResult}) ->
    {ok, Events}.

handle_event(Signal, Events) ->
    ok = file:write_file(Events, [atom_to_list(Signal), $\n], [append]),
    case Signal of
        sigusr1 -> ok = os:set_signal(sigusr1, ignore);
        sigusr2 -> ok = os:set_signal(sigusr1, default);
        _ -> ok
    end,
    {ok, Events}.

handle_call(_Request, Events) ->
    {ok, ok, Events}.

handle_info(_Info, Events) ->
    {ok, Events}.

terminate(_Args, _Events) ->
    ok.

code_change(_OldVsn, Events, _Extra) ->
    {ok, Events}.

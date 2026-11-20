%% `dreamvm_native:get_state/1,2`: read the diagnostic state of a process that
%% answers the `sys` system-message protocol, such as a native service or a
%% `gen_server`, without turning a busy or missing target into a caller crash.
%%
%% The request is the `{system, From, get_state}` message `sys:get_state/1`
%% sends. The reply route is a short-lived alias created by a process monitor,
%% so a reply that arrives after the call returned is dropped rather than left
%% in the caller's mailbox, and a target that exits is observed through the same
%% monitor.
%%
%%   * `{ok, State}` reply: `State`.
%%   * `{error, Reason}` reply: `{error, Reason}`.
%%   * any other reply `Reply`: `{error, {invalid_reply, Reply}}`.
%%   * the target is gone or exits first: `undefined`.
%%   * no reply within the timeout (default 5000 ms): `'$busy'`.
%%   * a target that is the caller: exit `{calling_self, {dreamvm_native,
%%     get_state, Args}}` with the original argument list.
%%   * a target that is not a pid, or a timeout that is neither a non-negative
%%     integer nor `infinity`: `badarg`.
%%
%% Messages unrelated to the request keep their mailbox order.
-module(dreamvm_native).
-export([get_state/1, get_state/2]).

-define(DEFAULT_TIMEOUT, 5000).

get_state(Target) ->
    get_state(Target, ?DEFAULT_TIMEOUT, [Target]).

get_state(Target, Timeout) ->
    get_state(Target, Timeout, [Target, Timeout]).

get_state(Target, Timeout, Args) when is_pid(Target), Timeout =:= infinity;
                                      is_pid(Target), is_integer(Timeout), Timeout >= 0 ->
    case Target =:= self() of
        true -> exit({calling_self, {dreamvm_native, get_state, Args}});
        false -> request(Target, Timeout)
    end;
get_state(_, _, Args) ->
    erlang:error(badarg, Args).

request(Target, Timeout) ->
    Monitor = erlang:monitor(process, Target, [{alias, demonitor}]),
    Tag = [alias | Monitor],
    Target ! {system, {self(), Tag}, get_state},
    receive
        {Tag, Reply} ->
            _ = erlang:demonitor(Monitor, [flush]),
            answer(Tag, Reply);
        {'DOWN', Monitor, process, _, _} ->
            undefined
    after Timeout ->
        _ = erlang:demonitor(Monitor, [flush]),
        %% A reply that landed while the timer fired still counts.
        receive
            {Tag, Reply} -> answer(Tag, Reply)
        after 0 ->
            '$busy'
        end
    end.

answer(_Tag, {ok, State}) -> State;
answer(_Tag, {error, _} = Error) -> Error;
answer(Tag, Reply) -> {error, {invalid_reply, {Tag, Reply}}}.

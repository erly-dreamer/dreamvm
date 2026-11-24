%% `dreamvm_native`: diagnostic introspection for native Rust processes and
%% `sys`-compatible services.
%%
%% `get_state/1,2` reads the diagnostic state of a process that answers the
%% `{system, From, get_state}` protocol (returning rendered `#[derive(Inspect)]`
%% maps for inspectable Rust services, `'$redacted'` when sensitive, `'$opaque'`
%% when opaque, `'$busy'` on timeout, and `undefined` when gone).
%%
%% `inspect_state/1,2` returns the tagged operator form:
%%   * `{ok, StateMap}` when inspectable (or `{ok, '$redacted'}` when sensitive),
%%   * `{opaque, TypeName}` when the target state does not derive `Inspect`,
%%   * `{busy, TimeoutMs}` when no reply arrives within `TimeoutMs`,
%%   * `noproc` when the target is dead or absent.
%%
%% `info/0,1` and `resource_info/0,1` are supplied by the VM runtime.
-module(dreamvm_native).
-export([spawn_link/2, spawn_link/3,
         build_info/0,
         get_state/1, get_state/2,
         inspect_state/1, inspect_state/2,
         info/0, info/1,
         resource_info/0, resource_info/1]).

-define(DEFAULT_TIMEOUT, 5000).

spawn_link(Type, Arguments) ->
    dreamvm:spawn_native(Type, Arguments).

spawn_link(Type, Arguments, Name) ->
    dreamvm:spawn_native(Type, Arguments, Name).

build_info() ->
    dreamvm:build_info().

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

inspect_state(Target) ->
    inspect_state(Target, ?DEFAULT_TIMEOUT, [Target]).

inspect_state(Target, Timeout) ->
    inspect_state(Target, Timeout, [Target, Timeout]).

inspect_state(Target, Timeout, Args) when is_pid(Target), Timeout =:= infinity;
                                          is_pid(Target), is_integer(Timeout), Timeout >= 0 ->
    case Target =:= self() of
        true -> exit({calling_self, {dreamvm_native, inspect_state, Args}});
        false ->
            case request_tagged(Target, Timeout) of
                noproc -> noproc;
                busy -> {busy, Timeout};
                {ok, '$opaque'} ->
                    Type = case info(Target) of
                        #{type := T} -> T;
                        _ -> gen_server
                    end,
                    {opaque, Type};
                {ok, State} -> {ok, State};
                {error, _} = Error -> Error
            end
    end;
inspect_state(_, _, Args) ->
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

request_tagged(Target, Timeout) ->
    Monitor = erlang:monitor(process, Target, [{alias, demonitor}]),
    Tag = [alias | Monitor],
    Target ! {system, {self(), Tag}, get_state},
    receive
        {Tag, {ok, State}} ->
            _ = erlang:demonitor(Monitor, [flush]),
            {ok, State};
        {Tag, {error, _} = Error} ->
            _ = erlang:demonitor(Monitor, [flush]),
            Error;
        {Tag, Other} ->
            _ = erlang:demonitor(Monitor, [flush]),
            {error, {invalid_reply, {Tag, Other}}};
        {'DOWN', Monitor, process, _, _} ->
            noproc
    after Timeout ->
        _ = erlang:demonitor(Monitor, [flush]),
        receive
            {Tag, {ok, State}} -> {ok, State};
            {Tag, {error, _} = Error} -> Error;
            {Tag, Other} -> {error, {invalid_reply, {Tag, Other}}}
        after 0 ->
            busy
        end
    end.

answer(_Tag, {ok, State}) -> State;
answer(_Tag, {error, _} = Error) -> Error;
answer(Tag, Reply) -> {error, {invalid_reply, {Tag, Reply}}}.

info() ->
    erlang:nif_error(undefined).

info(_Pid) ->
    erlang:nif_error(undefined).

resource_info() ->
    erlang:nif_error(undefined).

resource_info(_Label) ->
    erlang:nif_error(undefined).

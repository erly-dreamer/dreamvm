-module(dreamvm_native).
-moduledoc """
Supervision and diagnostic introspection for native Rust processes and
`sys`-compatible services.

`spawn_link/2,3` starts a registered Rust child by its type atom.
`get_state/1,2` reads the diagnostic state via the `{system, From, get_state}`
protocol.  `inspect_state/1,2` returns a tagged operator form:

* `{ok, StateMap}` - inspectable (or `{ok, '$redacted'}` when sensitive)
* `{opaque, TypeName}` - state does not derive `Inspect`
* `{busy, TimeoutMs}` - no reply within `TimeoutMs`
* `noproc` - target is dead or exited `normal`
* `{error, {down, Reason}}` - target exited abnormally before replying

`info/0,1` and `resource_info/0,1` are supplied by the VM runtime.
""".
-export([spawn_link/2, spawn_link/3,
         get_state/1, get_state/2,
         inspect_state/1, inspect_state/2,
         info/0, info/1,
         resource_info/0, resource_info/1]).

-define(DEFAULT_TIMEOUT, 5000).

-doc "Spawns and links a registered native Rust child of `Type` with `Arguments`.".
-spec spawn_link(atom(), term()) -> {ok, pid()} | {error, term()}.
spawn_link(Type, Arguments) ->
    case start(Type, Arguments, Type) of
        {raise, Reason} -> erlang:error(Reason, [Type, Arguments]);
        Result -> Result
    end.

-doc "Spawns and links a native Rust child registered as `Name`.".
-spec spawn_link(atom(), term(), atom()) -> {ok, pid()} | {error, term()}.
spawn_link(Type, Arguments, Name) ->
    case start(Type, Arguments, Name) of
        {raise, Reason} -> erlang:error(Reason, [Type, Arguments, Name]);
        Result -> Result
    end.

start(Type, Arguments, Name) when is_atom(Type), is_atom(Name) ->
    Ref = erlang:make_ref(),
    case '__dreamvm_host':start_native_child(Ref, Type, Arguments, Name,
                                             group_leader(), ancestors()) of
        pending ->
            receive
                {Ref, Result} -> Result
            end;
        Result ->
            Result
    end;
start(_, _, _) ->
    {raise, badarg}.

%% proc_lib's `[get_my_name() | get_ancestors()]`.
ancestors() ->
    Parent = case process_info(self(), registered_name) of
        {registered_name, Registered} -> Registered;
        _ -> self()
    end,
    case get('$ancestors') of
        Ancestors when is_list(Ancestors) -> [Parent | Ancestors];
        _ -> [Parent]
    end.

-doc "Reads diagnostic state from native process `Target` with default timeout.".
-spec get_state(pid()) -> term().
get_state(Target) ->
    get_state(Target, ?DEFAULT_TIMEOUT, [Target]).

-doc "Reads diagnostic state from native process `Target` with `Timeout`.".
-spec get_state(pid(), timeout()) -> term().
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

-doc "Returns tagged inspection result for native process `Target`.".
-spec inspect_state(pid()) ->
    {ok, term()} | {opaque, atom()} | {busy, timeout()} | noproc | {error, term()}.
inspect_state(Target) ->
    inspect_state(Target, ?DEFAULT_TIMEOUT, [Target]).

-doc "Returns tagged inspection result for `Target` with `Timeout`.".
-spec inspect_state(pid(), timeout()) ->
    {ok, term()} | {opaque, atom()} | {busy, timeout()} | noproc | {error, term()}.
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
        {'DOWN', Monitor, process, _, noproc} ->
            undefined;
        {'DOWN', Monitor, process, _, normal} ->
            undefined;
        {'DOWN', Monitor, process, _, Reason} ->
            {error, {down, Reason}}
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
        {'DOWN', Monitor, process, _, noproc} ->
            noproc;
        {'DOWN', Monitor, process, _, normal} ->
            noproc;
        {'DOWN', Monitor, process, _, Reason} ->
            {error, {down, Reason}}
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

-doc "Returns grouped cohort metadata for all native processes.".
-spec info() -> [map()].
info() ->
    erlang:nif_error(undef).

-doc "Returns metadata for native process `Pid`, or `undefined`.".
-spec info(pid()) -> map() | undefined.
info(_Pid) ->
    erlang:nif_error(undef).

-doc "Returns native resource counters across all registered types.".
-spec resource_info() -> map().
resource_info() ->
    erlang:nif_error(undef).

-doc "Returns live and leaked-destructor counts for resource `Label`.".
-spec resource_info(atom()) ->
    #{live => non_neg_integer(), leaked_destructors => non_neg_integer()} | undefined.
resource_info(_Label) ->
    erlang:nif_error(undef).

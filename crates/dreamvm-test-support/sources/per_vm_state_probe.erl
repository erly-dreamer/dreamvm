%% Probes for state that each VM in one OS process must own by itself: named
%% ETS tables, call-trace patterns, and the unique-integer sequences.
%%
%% The host-runtime test boots two VMs from these bytes and runs the same
%% probe in each, so a registry shared between the VMs shows up as one VM
%% observing the other's table, pattern, or duplicate integers.
-module(per_vm_state_probe).
-export([own_table/2, table_value/1, traced_calls/1, target/0,
         pattern_state/0, unique_integers/1]).

%% Starts a process that owns the named public table `Name` holding
%% `{value, Value}`, and returns its pid once the table exists.
own_table(Name, Value) ->
    Parent = self(),
    Owner = spawn(fun() ->
                          Name = ets:new(Name, [named_table, public]),
                          true = ets:insert(Name, {value, Value}),
                          Parent ! {self(), ready},
                          receive stop -> ok end
                  end),
    receive {Owner, ready} -> Owner end.

%% The value in table `Name`, or `undefined` when this VM has no such table.
table_value(Name) ->
    try ets:lookup(Name, value) of
        [{value, Value}] -> Value
    catch
        error:badarg -> undefined
    end.

%% Traces this process's calls to `target/0`, optionally after enabling a
%% local call-trace pattern for it, and returns how many calls were traced.
traced_calls(SetPattern) ->
    Self = self(),
    Tracer = spawn(fun() -> count_traces(Self, 0) end),
    1 = erlang:trace(Self, true, [call, {tracer, Tracer}]),
    case SetPattern of
        true -> 1 = erlang:trace_pattern({?MODULE, target, 0}, true, [local]);
        false -> ok
    end,
    ok = ?MODULE:target(),
    1 = erlang:trace(Self, false, [call]),
    Ref = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref} -> ok end,
    Tracer ! {done, Self},
    receive {traced, Count} -> Count end.

target() -> ok.

pattern_state() ->
    erlang:trace_info({?MODULE, target, 0}, traced).

count_traces(Parent, Count) ->
    receive
        {trace, Parent, call, {?MODULE, target, []}} ->
            count_traces(Parent, Count + 1);
        {done, Parent} ->
            Parent ! {traced, Count}
    end.

%% `N` plain and `N` monotonic unique integers, in the order they were made.
%% The probe runs without stdlib, so it does not use `lists`.
unique_integers(N) ->
    {repeat(fun() -> erlang:unique_integer() end, N),
     repeat(fun() -> erlang:unique_integer([monotonic]) end, N)}.

repeat(_Make, 0) -> [];
repeat(Make, N) -> [Make() | repeat(Make, N - 1)].

-module(debugger_inspection_probe).
-export([main/0, disabled/0, outer/1, inner/1, hibernate/0, finish/2, flat_sizes/0, flat_thresholds/0, hibernate_value/1, spinning_context/0, spinning_shape/0, spinning/1, spin/2, inspect_spinning/1, native_spin/2, inspect_native_spinning/1, producer_context/1, producer_start/1, external_spin/2, fun_spin/3, apply_spin/4, external_shape/0, fun_shape/0, apply_shape/0, mixed_context/0, mixed_shape/0, mixed_start/0, mixed_left/2, mixed_right/3, recursive_external/0, inspect_external_spinning/1, file_fallback_context/0, file_fallback_shape/0, bif_prebody_context/0, bif_prebody_shape/0, process_prebody_context/0, process_prebody_shape/0, unauthored_context/0, unauthored_shape/0, unauthored_start/0, unauthored_spin/3, process_prebody_start/0, process_prebody_spin/2, bif_prebody_start/0, bif_prebody_spin/2, file_fallback_start/0, file_fallback_spin/2]).
-compile(nowarn_deprecated_catch).

%% Ordinary suspension, not debugger registration or a breakpoint, grants
%% inspection. Keep a real caller, catch slot and retained graph on the stack.
outer(Value) ->
    Result = catch inner(Value),
    {outer, Result}.

inner(Value) ->
    ?MODULE ! {ready, self()},
    receive finish -> {inner, Value} end.

hibernate() ->
    ?MODULE ! {ready, self()},
    erlang:hibernate(?MODULE, finish, [alpha, [1, 2, 3]]).

finish(A, B) -> {A, B}.

result(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

wait_status(Pid, Status) ->
    wait_status(Pid, Status, erlang:monotonic_time(millisecond) + 5000).

wait_status(Pid, Status, Deadline) ->
    case process_info(Pid, status) of
        {status, Status} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_status(Pid, Status, Deadline) end;
                false -> error({status_timeout, Status, Other})
            end
    end.

ready(Pid) ->
    receive {ready, Pid} -> ok after 5000 -> error(ready_timeout) end,
    wait_status(Pid, waiting).

%% Code is an opaque next-instruction coordinate. Its concrete address is
%% engine-specific. Preserve its equality, positivity and distinct frame roles;
%% compare every function, line, slot and frame ordinal without normalization.
frame_shape(Frames) ->
    Codes = [Code || {_, _, #{code := Code}} <- Frames],
    true = lists:all(fun(Code) -> is_integer(Code) andalso Code > 0 end, Codes),
    true = length(Codes) =:= length(lists:usort(Codes)),
    [{No, function_shape(Function), Info#{code := {opaque, No}, slots := [slot_shape(Slot) || Slot <- maps:get(slots, Info)]}} ||
        {No, Function, Info} <- Frames].

check_slots(Pid, Limit, Frames) ->
    lists:foreach(
      fun({No, _, #{slots := Slots}}) ->
          lists:foreach(
            fun({Index, Value}) ->
                Value = erl_debugger:peek_stack_frame_slot(Pid, No, Index, Limit)
            end, lists:enumerate(0, Slots)),
          undefined = erl_debugger:peek_stack_frame_slot(Pid, No, length(Slots), Limit)
      end, Frames),
    undefined = erl_debugger:peek_stack_frame_slot(Pid, length(Frames), 0, Limit).

main() ->
    register(?MODULE, self()),
    Pid = spawn(?MODULE, outer, [[1, 2, 3]]),
    ready(Pid),
    running = erl_debugger:xregs_count(Pid),
    running = erl_debugger:stack_frames(Pid, 0),
    running = erl_debugger:peek_xreg(Pid, 0, 0),
    running = erl_debugger:peek_stack_frame_slot(Pid, 0, 0, 0),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    io:format("waiting=~0tp~n", [erl_debugger:xregs_count(Pid)]),
    lists:foreach(
      fun(Limit) ->
          Frames = erl_debugger:stack_frames(Pid, Limit),
          Frames = erl_debugger:stack_frames(Pid, Limit),
          check_slots(Pid, Limit, Frames),
          io:format("frames~p=~0tp~n", [Limit, frame_shape(Frames)])
      end, [0, 5, 6]),
    io:format("indices=~0tp~n",
              [[{Index, result(fun() -> erl_debugger:peek_xreg(Pid, Index, 0) end)} ||
                  Index <- [-4294967296, -1, 0, 2147483648, 4294967296, 1 bsl 60]]]),
    io:format("limits=~0tp~n",
              [[{Limit, result(fun() -> erl_debugger:stack_frames(Pid, Limit) end) =:=
                            erl_debugger:stack_frames(Pid, 0)} ||
                  Limit <- [-4294967296, 4294967296]]]),
    io:format("badargs=~0tp~n",
              [[result(fun() -> erl_debugger:xregs_count(self()) end),
                result(fun() -> erl_debugger:xregs_count(not_a_pid) end),
                result(fun() -> erl_debugger:peek_xreg(Pid, -1, 0) end),
                result(fun() -> erl_debugger:peek_xreg(Pid, 0, -1) end),
                result(fun() -> erl_debugger:stack_frames(Pid, 1 bsl 60) end),
                result(fun() -> erl_debugger:peek_stack_frame_slot(Pid, -1, 0, 0) end),
                result(fun() -> erl_debugger:peek_stack_frame_slot(Pid, 0, -1, 0) end)]]),
    true = erlang:resume_process(Pid),
    Ref = monitor(process, Pid),
    Pid ! finish,
    receive {'DOWN', Ref, process, Pid, normal} -> ok after 5000 -> error(exit_timeout) end,
    io:format("dead=~0tp~n", [[erl_debugger:xregs_count(Pid),
               erl_debugger:peek_xreg(Pid, 0, 0), erl_debugger:stack_frames(Pid, 0),
               erl_debugger:peek_stack_frame_slot(Pid, 0, 0, 0)]]),
    Hib = spawn(?MODULE, hibernate, []),
    ready(Hib),
    true = erlang:suspend_process(Hib),
    {status, suspended} = process_info(Hib, status),
    io:format("hibernate=~0tp~n", [{erl_debugger:xregs_count(Hib),
              [erl_debugger:peek_xreg(Hib, Index, 100) || Index <- [0, 1, 2, 3]],
              erl_debugger:peek_xreg(Hib, 2, 9),
              erl_debugger:peek_xreg(Hib, 2, 10),
              frame_shape(erl_debugger:stack_frames(Hib, 0))}]),
    halt().

disabled() ->
    io:format("disabled=~0tp~n", [[
        result(fun() -> erl_debugger:xregs_count(invalid) end),
        result(fun() -> erl_debugger:peek_xreg(invalid, invalid, invalid) end),
        result(fun() -> erl_debugger:stack_frames(invalid, invalid) end),
        result(fun() -> erl_debugger:peek_stack_frame_slot(invalid, invalid, invalid, invalid) end)]]),
    halt().

%% Flat size counts a repeated child on every edge, including module literals.
%% Keep runtime graphs and binary carrier windows beside the literal controls.
flat_sizes() ->
    Shared = binary_to_term(term_to_binary([1, 2, 3])),
    Inline = list_to_binary(lists:seq(1, 50)),
    Leased = list_to_binary(lists:seq(1, 80)),
    Window = binary:part(Leased, 3, 40),
    Bits = <<1:3>>,
    Captured = fun() -> Shared end,
    Flat = maps:from_list([{I, I + 1} || I <- lists:seq(1, 3)]),
    Large = maps:from_list([{I, I + 1} || I <- lists:seq(1, 64)]),
    Literal = literal_large(),
    ExtPid = binary_to_term(<<131, 88, 119, 14, "flat@elsewhere",
                             1:32, 0:32, 1:32>>),
    ExtPort = binary_to_term(<<131, 120, 119, 14, "flat@elsewhere",
                              1:64, 1:32>>),
    ExtRef = binary_to_term(<<131, 90, 3:16, 119, 14, "flat@elsewhere",
                             1:32, 1:32, 2:32, 3:32>>),
    Values = [{small, (1 bsl 59) - 1}, {boxed, 1 bsl 59},
              {large_integer, 1 bsl 80}, {float, 1.5}, {atom, alpha},
              {nil, []}, {empty_tuple, {}}, {list_literal, [1, 2, 3]},
              {list_runtime, Shared}, {shared_twice, {Shared, Shared}},
              {external_fun, fun erlang:length/1}, {captured_fun, Captured},
              {inline_binary, Inline}, {leased_binary, Leased},
              {binary_window, Window}, {partial_bits, Bits},
              {empty_map, #{}}, {flat_map, Flat}, {hamt_map, Large},
              {updated_hamt, Large#{5 => Shared}},
              {literal_hamt, Literal}, {nested_literal_map, literal_outer()},
              {hybrid_hamt, Literal#{5 => Shared}},
              {local_pid, self()}, {local_ref, make_ref()},
              {external_pid, ExtPid}, {external_port, ExtPort},
              {external_ref, ExtRef}],
    io:format("flat_sizes=~0tp~n", [[{Kind, result(fun() ->
                    erts_debug:flat_size(Value) end)} || {Kind, Value} <- Values]]),
    halt().

%% These are genuine module literals. The outer Store retains a compound
%% Fragment child containing another literal map, rather than a resident-only
%% tuple assembled after import.
literal_large() -> #{1 => 2, 2 => 3, 3 => 4, 4 => 5, 5 => 6, 6 => 7, 7 => 8, 8 => 9, 9 => 10, 10 => 11, 11 => 12, 12 => 13, 13 => 14, 14 => 15, 15 => 16, 16 => 17, 17 => 18, 18 => 19, 19 => 20, 20 => 21, 21 => 22, 22 => 23, 23 => 24, 24 => 25, 25 => 26, 26 => 27, 27 => 28, 28 => 29, 29 => 30, 30 => 31, 31 => 32, 32 => 33, 33 => 34, 34 => 35, 35 => 36, 36 => 37, 37 => 38, 38 => 39, 39 => 40, 40 => 41, 41 => 42, 42 => 43, 43 => 44, 44 => 45, 45 => 46, 46 => 47, 47 => 48, 48 => 49, 49 => 50, 50 => 51, 51 => 52, 52 => 53, 53 => 54, 54 => 55, 55 => 56, 56 => 57, 57 => 58, 58 => 59, 59 => 60, 60 => 61, 61 => 62, 62 => 63, 63 => 64, 64 => 65}.
literal_outer() -> #{1 => {#{1 => 2, 2 => 3, 3 => 4, 4 => 5, 5 => 6, 6 => 7, 7 => 8, 8 => 9, 9 => 10, 10 => 11, 11 => 12, 12 => 13, 13 => 14, 14 => 15, 15 => 16, 16 => 17, 17 => 18, 18 => 19, 19 => 20, 20 => 21, 21 => 22, 22 => 23, 23 => 24, 24 => 25, 25 => 26, 26 => 27, 27 => 28, 28 => 29, 29 => 30, 30 => 31, 31 => 32, 32 => 33, 33 => 34, 34 => 35, 35 => 36, 36 => 37, 37 => 38, 38 => 39, 39 => 40, 40 => 41, 41 => 42, 42 => 43, 43 => 44, 44 => 45, 45 => 46, 46 => 47, 47 => 48, 48 => 49, 49 => 50, 50 => 51, 51 => 52, 52 => 53, 53 => 54, 54 => 55, 55 => 56, 56 => 57, 57 => 58, 58 => 59, 59 => 60, 60 => 61, 61 => 62, 62 => 63, 63 => 64, 64 => 65}}, 2 => 3, 3 => 4, 4 => 5, 5 => 6, 6 => 7, 7 => 8, 8 => 9, 9 => 10, 10 => 11, 11 => 12, 12 => 13, 13 => 14, 14 => 15, 15 => 16, 16 => 17, 17 => 18, 18 => 19, 19 => 20, 20 => 21, 21 => 22, 22 => 23, 23 => 24, 24 => 25, 25 => 26, 26 => 27, 27 => 28, 28 => 29, 29 => 30, 30 => 31, 31 => 32, 32 => 33, 33 => 34, 34 => 35, 35 => 36, 36 => 37, 37 => 38, 38 => 39, 39 => 40, 40 => 41, 41 => 42, 42 => 43, 43 => 44, 44 => 45, 45 => 46, 46 => 47, 47 => 48, 48 => 49, 49 => 50, 50 => 51, 51 => 52, 52 => 53, 53 => 54, 54 => 55, 55 => 56, 56 => 57, 57 => 58, 58 => 59, 59 => 60, 60 => 61, 61 => 62, 62 => 63, 63 => 64, 64 => 65}.

hibernate_value(Value) ->
    ?MODULE ! {ready, self()},
    erlang:hibernate(?MODULE, finish, [Value, []]).

%% Compare cap decisions against each engine's own copied geometry. Preserve
%% the complete returned value, and collect the target before inspection.
flat_thresholds() ->
    register(?MODULE, self()),
    Large = maps:from_list([{I, I + 1} || I <- lists:seq(1, 64)]),
    Literal = literal_large(),
    Values = [{large_flat, Large}, {literal_store, Literal},
              {hybrid, Literal#{5 => [1, 2, 3]}},
              {nested_literal, literal_outer()}],
    Rows = [threshold(Kind, Value) || {Kind, Value} <- Values],
    io:format("thresholds=~0tp~n", [Rows]),
    halt().

threshold(Kind, Value) ->
    Pid = spawn(?MODULE, hibernate_value, [Value]),
    ready(Pid),
    true = erlang:garbage_collect(Pid),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    Args = [Value, []],
    Words = erts_debug:flat_size(Args),
    Below = result(fun() -> erl_debugger:peek_xreg(Pid, 2, Words - 1) end),
    Exact = result(fun() -> erl_debugger:peek_xreg(Pid, 2, Words) end),
    true = erlang:resume_process(Pid),
    exit(Pid, kill),
    {Kind, Below =:= {too_large, Words}, Exact =:= {value, Args}}.

%% Function metadata is a map, whose printed key order is not its meaning.
%% Retain every original field while sorting only this known metadata role.
function_shape(Info) when is_map(Info) ->
    #{function := MFA, line := Line} = Info,
    MFA = maps:get(function, Info),
    Line = maps:get(line, Info),
    {function, MFA, Rest} = maps:next(maps:iterator(Info, ordered)),
    {line, Line, Done} = maps:next(Rest),
    none = maps:next(Done),
    lists:sort(maps:to_list(Info));
function_shape(Internal) -> Internal.

slot_shape({'catch', Info}) -> {'catch', function_shape(Info)};
slot_shape(Value) -> Value.

%% Bind both homes and witness the actual loop before ordinary suspension.
%% Keep the raw register and frame views for stop-context qualification.
spinning_context() -> spinning_context(raw).
spinning_shape() -> spinning_context(shape).

spinning_context(Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    Pid = spawn_opt(?MODULE, spinning, [-7], [{scheduler, 2}]),
    receive {spin_ready, Pid, 2} -> ok after 5000 -> error(spin_ready_timeout) end,
    wait_function(Pid, {?MODULE, spin, 2}, erlang:monotonic_time(millisecond) + 5000),
    Ref = monitor(process, Pid),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    case Mode of
        raw -> io:format("spinning_raw=~0tp~n", [{Count, Registers, Frames}]);
        shape ->
            2 = Count,
            [{value, -7}, {value, Counter}] = Registers,
            true = is_integer(Counter) andalso Counter >= 0,
            io:format("spinning=~0tp~n", [{Count, [{value, -7}, {value, counter}], frame_shape(Frames)}])
    end,
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("spinning_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(spin_exit_timeout)
    end,
    halt().

spinning(Marker) ->
    ?MODULE ! {spin_ready, self(), erlang:system_info(scheduler_id)},
    spin(Marker, 0).

spin(Marker, Count) when is_integer(Marker), Marker < 0, is_integer(Count) -> spin(Marker, Count + 1); spin(Marker, Count) -> {Marker, Count}.

wait_function(Pid, Function, Deadline) ->
    case process_info(Pid, current_function) of
        {current_function, Function} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_function(Pid, Function, Deadline) end;
                false -> error({function_timeout, Function, Other})
            end
    end.

%% The owning runtime control first proves actual target execution with or
%% without its native service, then admits this original BEAM requester.
inspect_spinning(Pid) -> inspect_spinning(Pid, spin).

inspect_native_spinning(Pid) -> inspect_spinning(Pid, native_spin).

inspect_spinning(Pid, Function) ->
    Ref = monitor(process, Pid),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    wait_function(Pid, {?MODULE, Function, 2}, erlang:monotonic_time(millisecond) + 5000),
    2 = erl_debugger:xregs_count(Pid),
    Marker = erl_debugger:peek_xreg(Pid, 0, 100),
    Counter = erl_debugger:peek_xreg(Pid, 1, 100),
    Marker = erl_debugger:peek_xreg(Pid, 0, 100),
    Counter = erl_debugger:peek_xreg(Pid, 1, 100),
    {value, -7} = Marker,
    {value, Iteration} = Counter,
    true = is_integer(Iteration) andalso Iteration >= 0,
    undefined = erl_debugger:peek_xreg(Pid, 2, 100),
    Frames = erl_debugger:stack_frames(Pid, 100),
    Frames = erl_debugger:stack_frames(Pid, 100),
    Shape = spinning_frames_shape(Frames, Function),
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            killed = Reason,
            {2, [Marker, {value, counter}], Shape, Reason}
    after 5000 -> error(inspected_spin_exit_timeout)
    end.

spinning_frames_shape([{1, Info, Top}, {0, Internal, Bottom}], Function) ->
    #{function := {?MODULE, Function, 2}, line := Line} = Info,
    2 = map_size(Info),
    #{code := Code, slots := []} = Top,
    2 = map_size(Top),
    #{code := Terminal, slots := []} = Bottom,
    2 = map_size(Bottom),
    true = is_integer(Code) andalso Code > 0,
    true = is_integer(Terminal) andalso Terminal > 0,
    false = Code =:= Terminal,
    '<terminate process normally>' = Internal,
    [{1, [{function, {?MODULE, Function, 2}}, {line, Line}], #{code => {opaque, 1}, slots => []}},
     {0, Internal, #{code => {opaque, 0}, slots => []}}].

%% Keep the compound fallback in spin/2 as an independent interpreted control.
%% This scalar-only entry exercises the existing integer native product.
native_spin(Marker, Count) when is_integer(Marker), Marker < 0, is_integer(Count) -> native_spin(Marker, Count + 1); native_spin(Marker, _Count) -> Marker.

%% Observe the original admitted call arguments at each dynamic call family.
external_shape() -> producer_context(external, shape), halt().
fun_shape() -> producer_context(fun_call, shape), halt().
apply_shape() -> producer_context(variable_apply, shape), halt().

producer_context(Kind) -> producer_context(Kind, raw).

producer_context(Kind, Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    {Function, Arity} = case Kind of
        external -> {external_spin, 2};
        fun_call -> {fun_spin, 3};
        variable_apply -> {apply_spin, 4}
    end,
    Pid = spawn_opt(?MODULE, producer_start, [Kind], [{scheduler, 2}]),
    Ref = monitor(process, Pid),
    receive {producer_ready, Pid, 2} -> ok after 5000 -> error(producer_ready_timeout) end,
    wait_function(Pid, {?MODULE, Function, Arity}, erlang:monotonic_time(millisecond) + 5000),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    case Mode of
        raw -> io:format("producer_raw=~0tp~n", [{Kind, Count, Registers, Frames}]);
        shape ->
            Arity = Count,
            [{1, #{function := {?MODULE, Function, Arity}}, #{slots := []}},
             {0, '<terminate process normally>', #{slots := []}}] = Frames,
            {Shaped, Counter} = producer_registers(Kind, Registers),
            true = is_integer(Counter) andalso Counter >= 0,
            io:format("producer=~0tp~n", [{Kind, Count, Shaped, frame_shape(Frames)}])
    end,
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("producer_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(producer_exit_timeout)
    end,
    true = unregister(?MODULE),
    ok.

producer_start(Kind) ->
    ?MODULE ! {producer_ready, self(), erlang:system_info(scheduler_id)},
    case Kind of
        external -> external_spin(-7, 0);
        fun_call -> fun_spin(fun ?MODULE:fun_spin/3, -7, 0);
        variable_apply -> apply_spin(?MODULE, apply_spin, -7, 0)
    end.

external_spin(Marker, Count) -> ?MODULE:external_spin(Marker, Count + 1).
fun_spin(Fun, Marker, Count) -> Fun(Fun, Marker, Count + 1).
apply_spin(Module, Function, Marker, Count) -> apply(Module, Function, [Module, Function, Marker, Count + 1]).

producer_registers(external, [{value, -7}, {value, Counter}]) ->
    {[{value, -7}, {value, counter}], Counter};
producer_registers(fun_call, [{value, Fun}, {value, -7}, {value, Counter}]) ->
    true = Fun =:= fun ?MODULE:fun_spin/3,
    {[{value, Fun}, {value, -7}, {value, counter}], Counter};
producer_registers(variable_apply, [{value, ?MODULE}, {value, apply_spin}, {value, -7}, {value, Counter}]) ->
    {[{value, ?MODULE}, {value, apply_spin}, {value, -7}, {value, counter}], Counter}.

%% Scheduling may select either admitted callee. Validate its own complete
%% context before masking only that nondeterministic phase and counter.
mixed_context() -> mixed_context(raw).
mixed_shape() -> mixed_context(shape).

mixed_context(Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    Pid = spawn_opt(?MODULE, mixed_start, [], [{scheduler, 2}]),
    Ref = monitor(process, Pid),
    receive {mixed_ready, Pid, 2} -> ok after 5000 -> error(mixed_ready_timeout) end,
    wait_mixed_function(Pid, erlang:monotonic_time(millisecond) + 5000),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    {current_function, Current} = process_info(Pid, current_function),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    case Mode of
        raw -> io:format("mixed_raw=~0tp~n", [{Current, Count, Registers, Frames}]);
        shape ->
            {?MODULE, Function, Count} = Current,
            Counter = case {Function, Registers} of
                {mixed_left, [{value, -7}, {value, C}]} -> C;
                {mixed_right, [{value, -7}, {value, C}, {value, phase_tag}]} -> C
            end,
            true = is_integer(Counter) andalso Counter >= 0,
            [{1, #{function := Current, line := Line}, #{slots := []}},
             {0, '<terminate process normally>', #{slots := []}}] = Frames,
            ExpectedLine = mixed_line(Function),
            ExpectedLine = Line,
            [{1, [{function, Current}, {line, Line}], #{code := {opaque, 1}, slots := []}},
             {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}] = frame_shape(Frames),
            io:format("mixed=consistent_context~n", [])
    end,
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("mixed_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(mixed_exit_timeout)
    end,
    true = unregister(?MODULE),
    halt().

wait_mixed_function(Pid, Deadline) ->
    case process_info(Pid, current_function) of
        {current_function, {?MODULE, mixed_left, 2}} -> ok;
        {current_function, {?MODULE, mixed_right, 3}} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_mixed_function(Pid, Deadline) end;
                false -> error({mixed_function_timeout, Other})
            end
    end.

mixed_start() ->
    ?MODULE ! {mixed_ready, self(), erlang:system_info(scheduler_id)},
    mixed_left(-7, 0).

mixed_left(Marker, Count) -> mixed_right(Marker, Count + 1, phase_tag).
mixed_right(Marker, Count, _Tag) -> mixed_left(Marker, Count + 1).

mixed_line(mixed_left) -> 462;
mixed_line(mixed_right) -> 463.

%% A single original remote tail call keeps the same generation and entry.
recursive_external() -> ?MODULE:recursive_external().

inspect_external_spinning(Pid) -> inspect_spinning(Pid, external_spin).

%% A loaded file export which the native intercept chain genuinely declines.
file_fallback_context(Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    Pid = spawn_opt(?MODULE, file_fallback_start, [], [{scheduler, 2}]),
    Ref = monitor(process, Pid),
    receive {file_fallback_ready, Pid, 2} -> ok after 5000 -> error(file_fallback_ready_timeout) end,
    wait_file_fallback(Pid, erlang:monotonic_time(millisecond) + 5000),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    Current = process_info(Pid, current_function),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    print_file_fallback(Mode, Current, Count, Registers, Frames),
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("file_fallback_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(file_fallback_exit_timeout)
    end,
    true = unregister(?MODULE),
    halt().

wait_file_fallback(Pid, Deadline) ->
    case process_info(Pid, current_function) of
        {current_function, {?MODULE, file_fallback_spin, 2}} -> ok;
        {current_function, {file, format_error, 1}} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_file_fallback(Pid, Deadline) end;
                false -> error({file_fallback_function_timeout, Other})
            end
    end.

file_fallback_start() ->
    ?MODULE ! {file_fallback_ready, self(), erlang:system_info(scheduler_id)},
    file_fallback_spin(-7, 0).

file_fallback_spin(Marker, Count) ->
    "bad argument" = file:format_error(badarg),
    file_fallback_spin(Marker, Count + 1).


file_fallback_context() -> file_fallback_context(raw).
file_fallback_shape() -> file_fallback_context(shape).

print_file_fallback(raw, Current, Count, Registers, Frames) ->
    io:format("file_fallback_raw=~0tp~n", [{Current, Count, Registers, Frames}]);
print_file_fallback(shape, {current_function, Current}, Count, Registers, Frames) ->
    true = lists:all(fun({_, _, Info}) -> map_size(Info) =:= 2 end, Frames),
    Caller = {?MODULE, file_fallback_spin, 2},
    Counter = case {Current, Count, Registers, frame_shape(Frames)} of
        {Caller, 2, [{value, -7}, {value, C}],
         [{1, [{function, Caller}, {line, 522}], #{code := {opaque, 1}, slots := []}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C;
        {Caller, 1, [{value, "bad argument"}],
         [{1, [{function, Caller}, {line, 523}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C;
        {{file, format_error, 1}, 1, [{value, badarg}],
         [{2, [{function, {file, format_error, 1}}, {line, 374}],
           #{code := {opaque, 2}, slots := []}},
          {1, [{function, Caller}, {line, 523}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C
    end,
    true = is_integer(Counter) andalso Counter >= 0,
    io:format("file_fallback=consistent_context~n", []).


%% Canonical BIF ingress is separate from loaded BEAM call admission.
bif_prebody_context(Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    Pid = spawn_opt(?MODULE, bif_prebody_start, [], [{scheduler, 2}]),
    Ref = monitor(process, Pid),
    receive {bif_prebody_ready, Pid, 2} -> ok after 5000 -> error(bif_prebody_ready_timeout) end,
    wait_bif_prebody(Pid, erlang:monotonic_time(millisecond) + 5000),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    Current = process_info(Pid, current_function),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    print_bif_prebody(Mode, Current, Count, Registers, Frames),
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("bif_prebody_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(bif_prebody_exit_timeout)
    end,
    true = unregister(?MODULE),
    halt().

wait_bif_prebody(Pid, Deadline) ->
    case process_info(Pid, current_function) of
        {current_function, {?MODULE, bif_prebody_spin, 2}} -> ok;
        {current_function, {os, timestamp, 0}} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_bif_prebody(Pid, Deadline) end;
                false -> error({bif_prebody_function_timeout, Other})
            end
    end.

bif_prebody_start() ->
    ?MODULE ! {bif_prebody_ready, self(), erlang:system_info(scheduler_id)},
    bif_prebody_spin(-7, 0).

bif_prebody_spin(Marker, Count) ->
    _ = os:timestamp(),
    bif_prebody_spin(Marker, Count + 1).


bif_prebody_context() -> bif_prebody_context(raw).
bif_prebody_shape() -> bif_prebody_context(shape).

print_bif_prebody(raw, Current, Count, Registers, Frames) ->
    io:format("bif_prebody_raw=~0tp~n", [{Current, Count, Registers, Frames}]);
print_bif_prebody(shape, {current_function, Current}, Count, Registers, Frames) ->
    true = lists:all(fun({_, _, Info}) -> map_size(Info) =:= 2 end, Frames),
    Caller = {?MODULE, bif_prebody_spin, 2},
    Counter = case {Current, Count, Registers, frame_shape(Frames)} of
        {Caller, 2, [{value, -7}, {value, C}],
         [{1, [{function, Caller}, {line, 603}], #{code := {opaque, 1}, slots := []}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C;
        {Caller, 1, [{value, {Mega, Sec, Micro}}],
         [{1, [{function, Caller}, {line, L}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]}
          when (L =:= 604 orelse L =:= 605), is_integer(Mega), is_integer(Sec), is_integer(Micro) -> C;
        {{os, timestamp, 0}, 0, [],
         [{1, [{function, Caller}, {line, 604}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C
    end,
    true = is_integer(Counter) andalso Counter >= 0,
    io:format("bif_prebody=consistent_context~n", []).


%% A process-aware BIF has its own original prebody continuation.
process_prebody_context(Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    Pid = spawn_opt(?MODULE, process_prebody_start, [], [{scheduler, 2}]),
    Ref = monitor(process, Pid),
    receive {process_prebody_ready, Pid, 2} -> ok after 5000 -> error(process_prebody_ready_timeout) end,
    wait_process_prebody(Pid, erlang:monotonic_time(millisecond) + 5000),
    true = erlang:suspend_process(Pid),
    {status, suspended} = process_info(Pid, status),
    Current = process_info(Pid, current_function),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    print_process_prebody(Mode, Current, Count, Registers, Frames),
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("process_prebody_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(process_prebody_exit_timeout)
    end,
    true = unregister(?MODULE),
    halt().

wait_process_prebody(Pid, Deadline) ->
    case process_info(Pid, current_function) of
        {current_function, {?MODULE, process_prebody_spin, 2}} -> ok;
        {current_function, {erl_debugger, whereis, 0}} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_process_prebody(Pid, Deadline) end;
                false -> error({process_prebody_function_timeout, Other})
            end
    end.

process_prebody_start() ->
    ?MODULE ! {process_prebody_ready, self(), erlang:system_info(scheduler_id)},
    process_prebody_spin(-7, 0).

process_prebody_spin(Marker, Count) ->
    undefined = erl_debugger:whereis(),
    process_prebody_spin(Marker, Count + 1).


process_prebody_context() -> process_prebody_context(raw).
process_prebody_shape() -> process_prebody_context(shape).

print_process_prebody(raw, Current, Count, Registers, Frames) ->
    io:format("process_prebody_raw=~0tp~n", [{Current, Count, Registers, Frames}]);
print_process_prebody(shape, {current_function, Current}, Count, Registers, Frames) ->
    true = lists:all(fun({_, _, Info}) -> map_size(Info) =:= 2 end, Frames),
    Caller = {?MODULE, process_prebody_spin, 2},
    Counter = case {Current, Count, Registers, frame_shape(Frames)} of
        {Caller, 2, [{value, -7}, {value, C}],
         [{1, [{function, Caller}, {line, 683}], #{code := {opaque, 1}, slots := []}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C;
        {Caller, 1, [{value, undefined}],
         [{1, [{function, Caller}, {line, L}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]}
          when L =:= 684; L =:= 685 -> C;
        {{erl_debugger, whereis, 0}, 0, [],
         [{1, [{function, Caller}, {line, 684}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} -> C
    end,
    true = is_integer(Counter) andalso Counter >= 0,
    io:format("process_prebody=consistent_context~n", []).


%% An unauthored stop must refuse the query without retiring its target.
unauthored_context(Mode) ->
    register(?MODULE, self()),
    0 = process_flag(scheduler, 1),
    Pid = spawn_opt(?MODULE, unauthored_start, [], [{scheduler, 2}]),
    Ref = monitor(process, Pid),
    receive {unauthored_ready, Pid, 2} -> ok after 5000 -> error(unauthored_ready_timeout) end,
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    ok = select_unauthored_stop(Pid, Deadline),
    {status, suspended} = process_info(Pid, status),
    Current = process_info(Pid, current_function),
    Count = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Alive = is_process_alive(Pid),
    Status = process_info(Pid, status),
    Again = result(fun() -> erl_debugger:xregs_count(Pid) end),
    Registers = case Count of
        N when is_integer(N) -> [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, N - 1)];
        Other -> Other
    end,
    case Count of
        Live when is_integer(Live) ->
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, Live - 1)];
        _ -> ok
    end,
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    Frames = result(fun() -> erl_debugger:stack_frames(Pid, 100) end),
    print_unauthored(Mode, Current, Count, Again, Registers, Frames, Alive, Status),
    exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} ->
            io:format("unauthored_exit=~0tp~n", [Reason]),
            killed = Reason
    after 5000 -> error(unauthored_exit_timeout)
    end,
    true = unregister(?MODULE),
    halt().

wait_unauthored(Pid, Deadline) ->
    case process_info(Pid, current_function) of
        {current_function, {?MODULE, unauthored_spin, 3}} -> ok;
        {current_function, {erlang, list_to_existing_atom, 1}} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> receive after 1 -> wait_unauthored(Pid, Deadline) end;
                false -> error({unauthored_function_timeout, Other})
            end
    end.

unauthored_start() ->
    Name = lists:reverse("gnalre"), ?MODULE ! {unauthored_ready, self(), erlang:system_info(scheduler_id)},
    true = erlang:yield(), unauthored_spin(Name, -7, 0).

unauthored_spin(Name, Marker, Count) ->
    erlang = erlang:list_to_existing_atom(Name),
    unauthored_spin(Name, Marker, Count + 1).

unauthored_context() -> unauthored_context(raw).
unauthored_shape() -> unauthored_context(shape).

print_unauthored(raw, Current, Count, Again, Registers, Frames, Alive, Status) ->
    io:format("unauthored_raw=~0tp~n", [{Current, Count, Again, Registers, Frames, Alive, Status}]);
print_unauthored(shape, {current_function, Current}, Count, Again, Registers, Frames,
                 true, {status, suspended}) ->
    true = lists:all(fun({_, _, Info}) -> map_size(Info) =:= 2 end, Frames),
    Caller = {?MODULE, unauthored_spin, 3},
    {State, Counter} = case {Current, Count, Again, Registers, frame_shape(Frames)} of
        {Caller, 3, 3, [{value, "erlang"}, {value, -7}, {value, C}],
         [{1, [{function, Caller}, {line, 766}], #{code := {opaque, 1}, slots := []}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} ->
            {context_preserved, C};
        {Caller, 1, 1, [{value, erlang}],
         [{1, [{function, Caller}, {line, L}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}, {value, "erlang"}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]}
          when L =:= 767; L =:= 768 ->
            {context_preserved, C};
        {{erlang, list_to_existing_atom, 1}, 1, 1, [{value, "erlang"}],
         [{1, [{function, Caller}, {line, 767}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}, {value, "erlang"}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} ->
            {context_preserved, C};
        {Caller, {error, system_limit}, {error, system_limit}, {error, system_limit},
         [{1, [{function, Caller}, {line, 767}],
           #{code := {opaque, 1}, slots := [{value, C}, {value, -7}, {value, "erlang"}]}},
          {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]} ->
            {context_unavailable_target_preserved, C}
    end,
    true = is_integer(Counter) andalso Counter >= 0,
    io:format("unauthored=~p~n", [State]).


%% Startup yields after building the name to make conversion a natural stop.
%% The loop entry has a supported context. Resume only that exact snapshot
%% until the original conversion frame is suspended under the same deadline.
select_unauthored_stop(Pid, Deadline) ->
    true = erlang:monotonic_time(millisecond) < Deadline,
    wait_unauthored(Pid, Deadline),
    true = erlang:suspend_process(Pid),
    true = is_process_alive(Pid),
    {status, suspended} = process_info(Pid, status),
    Frames = erl_debugger:stack_frames(Pid, 100),
    Frames = erl_debugger:stack_frames(Pid, 100),
    true = lists:all(fun({_, _, Info}) -> map_size(Info) =:= 2 end, Frames),
    case frame_shape(Frames) of
        [{1, [{function, {?MODULE, unauthored_spin, 3}}, {line, 766}],
          #{code := {opaque, 1}, slots := []}},
         {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}] ->
            {current_function, {?MODULE, unauthored_spin, 3}} =
                process_info(Pid, current_function),
            3 = erl_debugger:xregs_count(Pid),
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, 2)],
            Registers = [erl_debugger:peek_xreg(Pid, I, 100) || I <- lists:seq(0, 2)],
            [{value, "erlang"}, {value, -7}, {value, C}] = Registers,
            true = is_integer(C) andalso C >= 0,
            true = erlang:resume_process(Pid),
            select_unauthored_stop(Pid, Deadline);
        [{1, [{function, {?MODULE, unauthored_spin, 3}}, {line, L}],
          #{code := {opaque, 1},
            slots := [{value, C}, {value, -7}, {value, "erlang"}]}},
         {0, '<terminate process normally>', #{code := {opaque, 0}, slots := []}}]
          when L =:= 767; L =:= 768 ->
            true = is_integer(C) andalso C >= 0,
            ok
    end.

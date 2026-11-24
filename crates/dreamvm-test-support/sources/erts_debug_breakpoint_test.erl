%% erts_debug:breakpoint/2 differential probe: argument verdicts, matched
%% counts (BIFs are never matched), the reroute of a marked function's calls
%% to the process's error_handler:breakpoint/3 for each kind of call, the
%% order against a call_count breakpoint, and int:i/1
%% interpreting a module through that reroute. The module is its own error
%% handler in the processes that use it.
-module(erts_debug_breakpoint_test).
-export([probe/0, interpret/0, breakpoint/3, undefined_function/3,
         undefined_lambda/3]).

-define(T, erts_debug_breakpoint_target).

breakpoint(M, F, Args) -> {rerouted, M, F, Args}.

undefined_function(M, F, Args) -> error_handler:undefined_function(M, F, Args).

undefined_lambda(M, F, Args) -> error_handler:undefined_lambda(M, F, Args).

probe() ->
    {module, ?T} = code:ensure_loaded(?T),
    {module, math} = code:ensure_loaded(math),
    Bad = [try erts_debug:breakpoint(P, B) catch C:R -> {C, R} end
           || {P, B} <- [{foo, true}, {{?T, double}, true}, {{?T, '_', 1}, true},
                         {{?T, double, x}, true}, {{1, double, 1}, true},
                         {{?T, double, 1}, 'maybe'}, {{'_', double, '_'}, true}]],
    Counts = [erts_debug:breakpoint(P, B)
              || {P, B} <- [{{?T, double, 1}, true}, {{?T, double, 1}, false},
                            {{?T, nosuch, 1}, true}, {{nosuch_module, '_', '_'}, true},
                            {{?T, sum, '_'}, true}, {{?T, sum, '_'}, false},
                            {{math, '_', '_'}, true}, {{math, '_', '_'}, false}]],
    Plain = in_handled_process(?MODULE, fun() -> ?T:outer(5) end),
    N = erts_debug:breakpoint({?T, inner, 1}, true),
    Calls = in_handled_process(?MODULE, fun() ->
        Fun = fun ?T:inner/1,
        [?T:outer(5), ?T:tail(6), ?T:inner(7), apply(?T, inner, [8]), Fun(9),
         ?T:double(10)]
    end),
    erlang:trace_pattern({?T, inner, 1}, true, [call_count]),
    _ = in_handled_process(?MODULE, fun() -> ?T:outer(1) end),
    Count = erlang:trace_info({?T, inner, 1}, call_count),
    erlang:trace_pattern({?T, inner, 1}, false, [call_count]),
    Off = erts_debug:breakpoint({?T, '_', '_'}, false),
    After = in_handled_process(?MODULE, fun() -> ?T:outer(5) end),
    [{bad, Bad}, {counts, Counts}, {plain, Plain}, {armed, N}, {calls, Calls},
     {call_count, Count}, {off, Off}, {after_off, After}].

%% int:i/1 marks every function of the module and error_handler:breakpoint/3
%% hands each call to the meta-interpreter.
interpret() ->
    {module, ?T} = int:i(?T),
    R = [?T:double(21), ?T:sum([1, 2, 3]), ?T:outer(4)],
    Interpreted = int:interpreted(),
    ok = int:n(?T),
    {R, Interpreted, int:interpreted(), ?T:double(1)}.

in_handled_process(Handler, Fun) ->
    Self = self(),
    Ref = make_ref(),
    spawn(fun() ->
        process_flag(error_handler, Handler),
        Self ! {Ref, Fun()}
    end),
    receive {Ref, V} -> V after 5000 -> timeout end.

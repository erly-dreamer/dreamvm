%% Real-BEAM structural differential for erlang:memory/0,1.
%% Numeric byte counts are VM-dependent; each result checks only the exact
%% category/order, same-snapshot relationships, and OTP error terminals.
-module(memory_query_parity).
-export([run/0]).

run() ->
    [{total, Total},
     {processes, Processes},
     {processes_used, ProcessesUsed},
     {system, System},
     {atom, Atom},
     {atom_used, AtomUsed},
     {binary, Binary},
     {code, Code},
     {ets, Ets}] = erlang:memory(),
    One = erlang:memory(total),
    Three = erlang:memory([atom, binary, atom]),
    Long = erlang:memory(lists:duplicate(80, total)),
    [Total =:= Processes + System,
     lists:all(fun(V) -> is_integer(V) andalso V >= 0 end,
               [Total, Processes, ProcessesUsed, System, Atom, AtomUsed,
                Binary, Code, Ets, One]),
     ProcessesUsed =< Processes,
     AtomUsed =< Atom,
     System >= Atom + Binary + Code + Ets,
     case Three of
         [{atom, A}, {binary, B}, {atom, A}] ->
             is_integer(A) andalso is_integer(B) andalso A >= 0 andalso B >= 0;
         _ -> false
     end,
     length(Long) =:= 80 andalso
         lists:all(fun(E) -> E =:= hd(Long) end, Long),
     error_class(fun() -> erlang:memory(17) end),
     error_class(fun() -> erlang:memory(no_such_memory_category) end),
     improper_tail_frame()].

error_class(Fun) ->
    try Fun() of
        _ -> no_error
    catch
        error:badarg -> badarg;
        error:function_clause -> function_clause;
        error:notsup -> notsup;
        Class:Reason -> {Class, Reason}
    end.

improper_tail_frame() ->
    try erlang:memory([total | bad_tail]) of
        _ -> no_error
    catch
        error:function_clause:Stack ->
            case Stack of
                [{erlang, memory_1, [bad_tail, Record], _} | _] ->
                    is_tuple(Record) andalso tuple_size(Record) =:= 10 andalso
                        element(1, Record) =:= memory;
                _ -> false
            end;
        Class:Reason -> {Class, Reason}
    end.

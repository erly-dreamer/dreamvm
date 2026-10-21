%% Exact public-reduction oracle for ERTS diagnostic printing.
%% All measured calls use the same compiled indirect apply in probe/3.
-module(term_printer_private_work).
-export([oracle/0, probe/3]).

oracle() ->
    Shallow = printer_map(1),
    Deep = printer_map(96),
    [worker(abs, erlang, abs, [1]),
     worker(shallow_string, erts_internal, term_to_string,
            [Shallow, undefined]),
     worker(deep_string, erts_internal, term_to_string,
            [Deep, undefined]),
     worker(bad_precision, erts_internal, term_to_string, [Deep, 1]),
     worker(shallow_display, erlang, display, [Shallow]),
     worker(deep_display, erlang, display, [Deep])].

worker(Label, Module, Function, Args) ->
    Parent = self(),
    Ref = make_ref(),
    {Pid, Monitor} = spawn_opt(
        fun() -> Parent ! {Ref, probe(Module, Function, Args)} end,
        [monitor, {min_heap_size, 1000000}]),
    Result = receive {Ref, Value} -> Value end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok end,
    {Label, Result}.

probe(Module, Function, Args) ->
    GcBefore = erlang:process_info(self(), garbage_collection_info),
    {reductions, Before} = erlang:process_info(self(), reductions),
    Result = try apply(Module, Function, Args) of
        Value -> {ok, Value}
    catch
        error:badarg -> badarg
    end,
    {reductions, After} = erlang:process_info(self(), reductions),
    GcAfter = erlang:process_info(self(), garbage_collection_info),
    {After - Before, GcBefore =:= GcAfter, summarize(Result)}.

summarize({ok, Value}) when is_list(Value) ->
    {list, length(Value), erlang:phash2(Value)};
summarize(Result) -> Result.

printer_map(Depth) ->
    Hybrid = lists:foldl(fun(N, Acc) -> Acc#{N => N} end,
                         #{}, lists:seq(1, 40)),
    Left = deep_key(Depth, {Hybrid, alpha}),
    Right = deep_key(Depth, {Hybrid, beta}),
    maps:from_list([{Left, left}, {Right, right} |
                    [{N, N} || N <- lists:seq(1, 30)]]).

deep_key(0, Leaf) -> Leaf;
deep_key(N, Leaf) -> {deep_key(N - 1, Leaf), N}.

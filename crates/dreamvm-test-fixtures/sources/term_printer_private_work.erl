%% Exact public-reduction oracle for ERTS diagnostic printing.
%% All measured calls use the same compiled indirect apply in probe/3.
-module(term_printer_private_work).
-export([oracle/0, printer_strings/0, sort_receipt/0,
         sort_worker_receipt/0, two_spawn_repro/0, probe/3]).

oracle() ->
    Shallow = printer_map(1),
    Deep = printer_map(96),
    worker_rows([{abs, erlang, abs, [1]},
                 {shallow_string, erts_internal, term_to_string,
                  [Shallow, undefined]},
                 {deep_string, erts_internal, term_to_string,
                  [Deep, undefined]},
                 {bad_precision, erts_internal, term_to_string, [Deep, 1]},
                 {shallow_display, erlang, display, [Shallow]},
                 {deep_display, erlang, display, [Deep]}]).

%% A separate scheduler regression: a second monitored child carrying the
%% shallow map must run after the first child exits and sends its DOWN.
two_spawn_repro() ->
    Shallow = printer_map(1),
    [worker(abs, erlang, abs, [1]),
     worker(shallow_string, erts_internal, term_to_string,
            [Shallow, undefined])].

%% Return complete byte charlists with stable diagnostic order. Hybrid map
%% association order is VM-local and belongs only in the receipt workload.
printer_strings() ->
    Stable = {alpha, #{1 => one, 2 => two}, [65, 66], <<0, 1, 255>>},
    Long = lists:duplicate(300, $x),
    {erts_internal:term_to_string(Stable, undefined),
     erts_internal:term_to_string(Long, undefined)}.

%% Two associations fit one snapshot slice. The 4096-level common key prefix
%% forces a retained exact-order comparison; precision keeps the result short.
sort_receipt() ->
    probe(erts_internal, term_to_string, sort_args()).

sort_worker_receipt() ->
    {sort, Receipt} = worker(sort, erts_internal, term_to_string,
                             sort_args()),
    Receipt.

sort_args() ->
    Hybrid = hybrid(),
    Left = deep_key(4096, {Hybrid, alpha}),
    Right = deep_key(4096, {Hybrid, beta}),
    [#{Left => left, Right => right}, 2].

worker(Label, Module, Function, Args) ->
    Parent = self(),
    Ref = make_ref(),
    {Pid, Monitor} = spawn_opt(
        fun() -> Parent ! {Ref, probe(Module, Function, Args)} end,
        [monitor, {min_heap_size, 1000000}]),
    Result = receive
        {Ref, Value} -> Value;
        {'DOWN', Monitor, process, Pid, Reason} ->
            error({probe_failed, Label, Reason})
    end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok end,
    {Label, Result}.

worker_rows(Rows) ->
    Parent = self(),
    Ref = make_ref(),
    {Pid, Monitor} = spawn_opt(
        fun() ->
            Parent ! {Ref, [{Label, probe(Module, Function, Args)} ||
                             {Label, Module, Function, Args} <- Rows]}
        end,
        [monitor, {min_heap_size, 1000000}]),
    Result = receive
        {Ref, Value} -> Value;
        {'DOWN', Monitor, process, Pid, Reason} ->
            error({probe_failed, rows, Reason})
    end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok end,
    Result.

probe(Module, Function, Args) ->
    GcBefore = erlang:process_info(self(), garbage_collection),
    {reductions, Before} = erlang:process_info(self(), reductions),
    Result = try apply(Module, Function, Args) of
        Value -> {ok, Value}
    catch
        error:badarg -> badarg
    end,
    {reductions, After} = erlang:process_info(self(), reductions),
    GcAfter = erlang:process_info(self(), garbage_collection),
    {After - Before, GcBefore =:= GcAfter, summarize(Result)}.

summarize({ok, Value}) when is_list(Value) ->
    {list, length(Value), erlang:phash2(Value)};
summarize(Result) -> Result.

printer_map(Depth) ->
    Hybrid = hybrid(),
    Left = deep_key(Depth, {Hybrid, alpha}),
    Right = deep_key(Depth, {Hybrid, beta}),
    maps:from_list([{Left, left}, {Right, right} |
                    [{N, N} || N <- lists:seq(1, 30)]]).

hybrid() ->
    lists:foldl(fun(N, Acc) -> Acc#{N => N} end,
                #{}, lists:seq(1, 40)).

deep_key(0, Leaf) -> Leaf;
deep_key(N, Leaf) -> {deep_key(N - 1, Leaf), N}.

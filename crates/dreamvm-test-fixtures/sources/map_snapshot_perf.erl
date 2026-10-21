%% Fixed-work consumer for the existing resident snapshot/iteration producer.
%% Representation is separately qualified against source/3's original live root.
-module(map_snapshot_perf).
-export([run/5, source/3, proof/3]).

source(bulk, Kind, Size) ->
    maps:from_list(pairs(1, Size, Kind));
source(persistent, Kind, Size) ->
    Map = source(bulk, Kind, Size),
    persistent_term:put({?MODULE, source}, Map),
    persistent_term:get({?MODULE, source});
source(mostly_base, Kind, Size) ->
    Map = source(persistent, Kind, Size),
    maps:put(key(1, Kind), 0, Map);
source(mutated, Kind, Size) when Size > 32 ->
    Flat = maps:from_list(pairs(1, 32, Kind)),
    grow(33, Size, Kind, Flat).

grow(I, Size, _, Map) when I > Size -> Map;
grow(I, Size, Kind, Map) ->
    Key = key(I, Kind),
    grow(I + 1, Size, Kind, Map#{Key => value(I, Kind)}).

pairs(I, Size, _) when I > Size -> [];
pairs(I, Size, Kind) -> [{key(I, Kind), value(I, Kind)} | pairs(I + 1, Size, Kind)].
key(I, inline) -> I;
key(I, scalar) -> I;
key(I, compound) -> {key, [I, I + 1], <<I:32>>}.
value(I, inline) -> I;
value(I, _) -> {value, I, [I, I + 1]}.

run(Builder, Kind, Size, Operation0, Rounds) when Rounds > 0 ->
    Map = source(Builder, Kind, Size),
    Size = map_size(Map),
    {Name, RetainedCells} = case Operation0 of
        {Op, Cells} when Cells >= 0 -> {Op, Cells};
        Op -> {Op, 0}
    end,
    Operation = case Name of
        merge -> {merge, maps:put(key(1, Kind), -1, Map)};
        _ -> Name
    end,
    Retained = lists:seq(1, RetainedCells),
    put(snapshot_retained_heap, Retained),
    First = traversal(Map, Operation),
    Expected = case Name of
        merge -> [{key(1, Kind), -1} | pairs(2, Size, Kind)];
        _ -> expected_pairs(Builder, Kind, Size)
    end,
    true = lists:sort(First) =:= lists:sort(Expected),
    repeat(Rounds - 1, Map, Operation, First),
    Size = map_size(Map),
    Retained = erase(snapshot_retained_heap),
    RetainedCells = length(Retained),
    cleanup(Builder),
    {Size, Rounds, First}.

expected_pairs(mostly_base, Kind, Size) -> [{key(1, Kind), 0} | pairs(2, Size, Kind)];
expected_pairs(_, Kind, Size) -> pairs(1, Size, Kind).

cleanup(Builder) when Builder =:= persistent; Builder =:= mostly_base ->
    persistent_term:erase({?MODULE, source}), ok;
cleanup(_) -> ok.

repeat(0, _, _, _) -> ok;
repeat(Left, Map, Operation, Expected) ->
    Expected = traversal(Map, Operation),
    repeat(Left - 1, Map, Operation, Expected).

traversal(Map, {merge, Right}) -> maps:to_list(maps:merge(Map, Right));
traversal(Map, to_list) -> maps:to_list(Map);
traversal(Map, next) -> consume(maps:iterator(Map), []);
traversal(Map, ordered) -> maps:to_list(maps:iterator(Map, ordered));
traversal(Map, keys_values) -> lists:zip(maps:keys(Map), maps:values(Map)).

consume(Iterator, Acc) ->
    case maps:next(Iterator) of
        none -> lists:reverse(Acc);
        {K, V, Next} -> consume(Next, [{K, V} | Acc])
    end.

%% Companion scheduler law inspects this exact map in its original dictionary
%% through the existing root/lease query, before and after real major GC.
%% No map is exported to Rust and imported back into the measured traversal.
proof(Builder, Kind, Size) ->
    Map = source(Builder, Kind, Size),
    Expected = lists:sort(expected_pairs(Builder, Kind, Size)),
    Expected = lists:sort(traversal(Map, to_list)),
    Order = proof_order(Map, Kind, Size),
    put(snapshot_source, Map),
    put(snapshot_stage, 0),
    proof_wait(Map, Expected, Kind, Size, Order).

%% Compare every association in order on this same live map. Carry the original
%% sequence across collection; no separately rebuilt map is an order witness.
proof_order(Map, scalar, 1024) ->
    Order = traversal(Map, to_list),
    Order = traversal(Map, next),
    Order = traversal(Map, keys_values),
    Order;
proof_order(_, _, _) -> unchecked.

proof_wait(Map, Expected, Kind, Size, Order) ->
    receive
        collect ->
            true = erts_internal:garbage_collect(major),
            Expected = lists:sort(traversal(Map, to_list)),
            Order = proof_order(Map, Kind, Size),
            put(snapshot_stage, 1),
            proof_wait(Map, Expected, Kind, Size, Order);
        traverse ->
            Expected = lists:sort(traversal(Map, to_list)),
            Order = proof_order(Map, Kind, Size),
            put(snapshot_stage, 2),
            proof_wait(Map, Expected, Kind, Size, Order);
        stop -> erase(snapshot_source), erase(snapshot_stage),
                persistent_term:erase({?MODULE, source}), ok
    end.

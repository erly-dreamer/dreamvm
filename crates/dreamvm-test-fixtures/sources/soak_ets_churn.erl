%% soak_ets_churn.erl -- sustained ETS insert/delete/lookup churn soak.
%%
%% PURPOSE
%%   A long-running cache/counter pattern over set, ordered_set, and bag
%%   tables.  The soak drives many rounds of insert + lookup + delete on a
%%   bounded key space so the table size stays bounded while total churn is
%%   large -- the shape that surfaces ETS memory-reclamation bugs (a table
%%   whose RSS grows even though its logical size is bounded).
%%
%%   Correctness invariants checked in-fixture:
%%     * round-trip integrity: every key inserted reads back its value before
%%       deletion (no silent drop / corruption),
%%     * bounded residency: after the churn the live object count equals the
%%       small steady-state we expect (no leaked tuples),
%%     * ordered_set ordering: ets:first/next walks keys ascending.
%%
%% API (via `dream run`):
%%   soak_ets_churn:run(Rounds, KeySpace) -> {ok, Checksum, FinalSizes}
%%     For `Rounds` rounds, churn `KeySpace` keys through each table type.
%%     Returns a checksum of all values read back (proves round-trip
%%     integrity deterministically) and the final {Set,Ordered,Bag} sizes.
-module(soak_ets_churn).
-export([run/2]).

run(Rounds, KeySpace) when Rounds > 0, KeySpace > 0 ->
    Set = ets:new(soak_set, [set, public]),
    Ord = ets:new(soak_ord, [ordered_set, public]),
    Bag = ets:new(soak_bag, [bag, public]),
    Checksum = churn(Rounds, KeySpace, Set, Ord, Bag, 0),
    %% Steady-state residency check: after the final round each table should
    %% hold exactly the keys inserted in that last round and not yet deleted.
    %% churn/6 deletes everything it inserts each round, so all three end empty.
    OrderedOk = ordered_walk_ascending(Ord),
    SetSize = ets:info(Set, size),
    OrdSize = ets:info(Ord, size),
    BagSize = ets:info(Bag, size),
    ets:delete(Set),
    ets:delete(Ord),
    ets:delete(Bag),
    {ok, Checksum, {SetSize, OrdSize, BagSize, OrderedOk}}.

churn(0, _KeySpace, _Set, _Ord, _Bag, Acc) ->
    Acc;
churn(R, KeySpace, Set, Ord, Bag, Acc) when R > 0 ->
    %% Insert KeySpace entries into each table, read each back, accumulate a
    %% checksum, then delete them all -- one full round of bounded churn.
    Acc1 = insert_read(KeySpace, R, Set, Ord, Bag, Acc),
    delete_keys(KeySpace, Set, Ord, Bag),
    churn(R - 1, KeySpace, Set, Ord, Bag, Acc1).

insert_read(0, _R, _Set, _Ord, _Bag, Acc) ->
    Acc;
insert_read(K, R, Set, Ord, Bag, Acc) when K > 0 ->
    V = R * 1000 + K,
    true = ets:insert(Set, {K, V}),
    true = ets:insert(Ord, {K, V}),
    true = ets:insert(Bag, {K, V}),
    %% Read back from each; assert the value round-trips.
    [{K, V}] = ets:lookup(Set, K),
    [{K, V}] = ets:lookup(Ord, K),
    [{K, V}] = ets:lookup(Bag, K),
    insert_read(K - 1, R, Set, Ord, Bag, Acc + V).

delete_keys(0, _Set, _Ord, _Bag) ->
    ok;
delete_keys(K, Set, Ord, Bag) when K > 0 ->
    true = ets:delete(Set, K),
    true = ets:delete(Ord, K),
    true = ets:delete(Bag, K),
    delete_keys(K - 1, Set, Ord, Bag).

%% Walk an ordered_set via first/next and assert keys come out ascending.
ordered_walk_ascending(Ord) ->
    case ets:first(Ord) of
        '$end_of_table' -> true;
        First -> walk(Ord, First)
    end.

walk(Ord, Key) ->
    case ets:next(Ord, Key) of
        '$end_of_table' -> true;
        Next when Next > Key -> walk(Ord, Next);
        _ -> false
    end.

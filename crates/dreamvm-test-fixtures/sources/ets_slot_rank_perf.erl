%% Real selected ets:slot/2 consumer. No table identifier leaves the VM.
-module(ets_slot_rank_perf).
-export([owner/3, queries/5, await_one/0]).

await_one() -> receive Message -> Message end.

owner(Ready, Size, Type) ->
    ets_slot_rank_table = ets:new(ets_slot_rank_table, [named_table, public, Type]),
    populate(Size),
    Size = ets:info(ets_slot_rank_table, size),
    Ready ! {owner_ready, self(), Size},
    receive stop ->
        true = ets:delete(ets_slot_rank_table),
        undefined = ets:info(ets_slot_rank_table),
        ok
    end.

populate(0) -> ok;
populate(N) ->
    true = ets:insert(ets_slot_rank_table, object(N)),
    populate(N - 1).

object(N) -> {N, {value, N, [N, N + 1], #{key => N}}}.

queries(Report, Case, Size, Calls, Walks) ->
    receive go -> ok end,
    %% Freeze the complete vector once, then compare every subsequent result
    %% to that exact graph. Ordered rows additionally prove every position;
    %% hash rows prove full coverage without claiming OTP bucket geometry.
    Vector = case Case of
        hashslot -> hash_vector(0, []);
        _ -> []
    end,
    case Case of
        fullwalk -> walks(Walks, Size);
        hashslot -> hash_calls(Calls, 0, Vector);
        _ -> point_calls(Calls, Case, Size)
    end,
    Report ! {slot_work_done, self(), Calls, Walks, Vector},
    receive finish -> ok end.

point_calls(0, _, _) -> ok;
point_calls(Left, Case, Size) ->
    case Case of
        first -> Expected = object(1), [Expected] = ets:slot(ets_slot_rank_table, 0);
        middle -> Rank = Size div 2, Expected = object(Rank + 1),
                  [Expected] = ets:slot(ets_slot_rank_table, Rank);
        final -> Expected = object(Size), [Expected] = ets:slot(ets_slot_rank_table, Size - 1);
        lookup -> Key = ((Left - 1) rem Size) + 1, Expected = object(Key),
                  [Expected] = ets:lookup(ets_slot_rank_table, Key)
    end,
    point_calls(Left - 1, Case, Size).

walks(0, _) -> ok;
walks(Left, Size) ->
    walk(0, Size),
    '$end_of_table' = ets:slot(ets_slot_rank_table, Size),
    walks(Left - 1, Size).

walk(Size, Size) -> ok;
walk(Rank, Size) ->
    Expected = object(Rank + 1),
    [Expected] = ets:slot(ets_slot_rank_table, Rank),
    walk(Rank + 1, Size).

hash_vector(16, Acc) ->
    '$end_of_table' = ets:slot(ets_slot_rank_table, 16),
    Vector = lists:reverse(Acc),
    Expected = objects(1, 1024),
    Expected = lists:sort(lists:append(Vector)),
    Vector;
hash_vector(Slot, Acc) ->
    Objects = ets:slot(ets_slot_rank_table, Slot),
    true = is_list(Objects),
    hash_vector(Slot + 1, [Objects | Acc]).

objects(N, Size) when N > Size -> [];
objects(N, Size) -> [object(N) | objects(N + 1, Size)].

hash_calls(0, _, _) -> ok;
hash_calls(Left, Slot, Vector) ->
    Expected = lists:nth(Slot + 1, Vector),
    Expected = ets:slot(ets_slot_rank_table, Slot),
    hash_calls(Left - 1, (Slot + 1) rem 16, Vector).

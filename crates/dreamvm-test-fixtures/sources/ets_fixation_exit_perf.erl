%% Real fixation producers and natural selected exits. No host fixation vector.
-module(ets_fixation_exit_perf).
-export([owner/2, await_one/0, await_fixers/1, fixer/2, target/2,
         pairs/2, inspect/1]).

await_one() -> receive Message -> Message end.

owner(Ready, Names) ->
    create(Names),
    Ready ! {owner_ready, self(), length(Names)},
    receive stop -> delete(Names), ok end.

create([]) -> ok;
create([Name | Rest]) ->
    Name = ets:new(Name, [named_table, public, set]),
    populate(Name, 64),
    create(Rest).

populate(_, 0) -> ok;
populate(Name, N) ->
    true = ets:insert(Name, object(N)),
    populate(Name, N - 1).

object(N) -> {N, {value, N, [N, N + 1], #{key => N}}}.

delete([]) -> ok;
delete([Name | Rest]) ->
    false = ets:info(Name, fixed),
    true = ets:delete(Name),
    undefined = ets:info(Name),
    delete(Rest).

await_fixers(Count) -> await_fixers(Count, []).
await_fixers(0, Acc) -> {fixers_ready, lists:reverse(Acc)};
await_fixers(Count, Acc) ->
    receive {fixer_ready, Pid, Tables} ->
        await_fixers(Count - 1, [{Pid, Tables} | Acc])
    end.

fixer(Ready, Names) ->
    fix_names(Names, true),
    Ready ! {fixer_ready, self(), length(Names)},
    %% Returning releases every nested count through selected owner exit.
    receive stop -> ok end.

target(Names, Nesting) ->
    nested(Names, Nesting),
    {target_done, self(), Nesting, length(Names)}.

nested(_, 0) -> ok;
nested(Names, Count) ->
    fix_names(Names, true),
    nested(Names, Count - 1).

fix_names([], _) -> ok;
fix_names([Name | Rest], Fix) ->
    true = ets:safe_fixtable(Name, Fix),
    fix_names(Rest, Fix).

pairs(Names, Count) ->
    do_pairs(Names, Count),
    {pairs_done, self(), Count, length(Names)}.

do_pairs(_, 0) -> ok;
do_pairs(Names, Count) ->
    fix_names(Names, true),
    fix_names(Names, false),
    do_pairs(Names, Count - 1).

inspect(Names) -> {fixation_inspection, self(), inspect_tables(Names)}.
inspect_tables([]) -> [];
inspect_tables([Name | Rest]) ->
    %% Every original compound row is checked at each quiescent observation.
    check_rows(Name, 64),
    64 = ets:info(Name, size),
    [{Name, ets:info(Name, fixed), ets:info(Name, safe_fixed)}
     | inspect_tables(Rest)].

check_rows(_, 0) -> ok;
check_rows(Name, N) ->
    Expected = object(N),
    [Expected] = ets:lookup(Name, N),
    check_rows(Name, N - 1).

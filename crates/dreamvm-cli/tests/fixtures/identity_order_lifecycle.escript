#!/usr/bin/env escript
%%! -noshell
-mode(compile).

-define(MNESIA_OPERATION_TIMEOUT_MS, 1000).
-define(MNESIA_CLEANUP_TIMEOUT_MS, 1000).

%% Pinned-OTP characterization for ADR 0040. Keep every reported value stable:
%% raw pids and node creations vary between runs, so this probe projects keys
%% and registry owners to semantic labels and reports only creation predicates.

main(_) ->
    %% A separate process guarantees a DREAM lifecycle regression cannot leave
    %% the differential wedged forever. A successful probe halts first.
    spawn(fun() -> timer:sleep(20000), halt(2) end),

    P = self(),
    C0 = erlang:system_info(creation),
    H0 = erlang:phash2(P),

    {ok, _} = net_kernel:start([mnode, shortnames]),
    Cm = erlang:system_info(creation),
    Hm = erlang:phash2(P),
    MnodeBytes = term_to_binary(P),
    ok = net_kernel:stop(),
    CstopM = erlang:system_info(creation),
    HstopM = erlang:phash2(P),

    %% Decoding after stop makes E retain the first distributed incarnation as
    %% an External pid while P continues to resolve through the local node.
    E = binary_to_term(MnodeBytes),
    Registry = new_global_registry(P, E),
    ok = start_isolated_mnesia(),
    try
        M = #{P => internal, E => external},
        T = new_ordered_set(P, E),
        TUpdateP = new_ordered_set(P, E),
        TUpdateE = new_ordered_set(P, E),
        TDeleteP = new_ordered_set(P, E),
        TDeleteE = new_ordered_set(P, E),
        TCache = new_ordered_set(P, E),
        TChunk = new_ordered_set(P, E),
        TSelect = new_ordered_set(P, E),
        true = ets:insert(TSelect, [{{range, 1}, first}, {{range, 2}, second}]),
        TRounds = new_ordered_set(P, E),
        true = ets:insert(TRounds, [{{range, N}, N} || N <- lists:seq(1, 1000)]),
        TCounterCache = ets:new(identity_counter_cache, [ordered_set]),
        true = ets:insert(TCounterCache, [{P, 0}, {E, 0}]),
        Mnesia = new_mnesia_tables(P, E),

        PreActivation =
            {map_state(M, P, E),
             ordered_set_state(T, P, E),
             global_registry_state(main, Registry, P, E),
             mnesia_state(maps:get(main, Mnesia), P, E)},

        {ok, _} = net_kernel:start([anode, shortnames]),
        Ca1 = erlang:system_info(creation),
        Ha1 = erlang:phash2(P),
        ok = check_ordered_update_cache(TCache, TCounterCache, P, E),
        Active =
            {map_state(M, P, E),
             ordered_set_state(T, P, E),
             ordered_set_mutations(TUpdateP, TUpdateE,
                                   TDeleteP, TDeleteE, P, E),
             ordered_chunk_stack(TChunk, P, E),
             ordered_select_stack(TSelect, TRounds, P, E),
             global_registry_state(main, Registry, P, E),
             global_registry_mutations(Registry, P, E),
             mnesia_state(maps:get(main, Mnesia), P, E),
             mnesia_mutations(Mnesia, P, E)},

        AnodeBytes = term_to_binary(P),
        ok = net_kernel:stop(),
        CstopA1 = erlang:system_info(creation),
        HstopA1 = erlang:phash2(P),
        Stopped =
            {map_state(M, P, E),
             ordered_set_state(T, P, E),
             global_registry_state(main, Registry, P, E),
             mnesia_state(maps:get(main, Mnesia), P, E)},

        %% Keep the first anode incarnation alive as an External pid. Restarting
        %% the same node name must choose a different creation rather than alias it
        %% with the retained Internal pid.
        AOld = binary_to_term(AnodeBytes),
        BeforeRestart =
            {node(P) =:= node(AOld), P =:= AOld, P == AOld,
             P < AOld, AOld < P},
        {ok, _} = net_kernel:start([anode, shortnames]),
        Ca2 = erlang:system_info(creation),
        Ha2 = erlang:phash2(P),
        Restarted =
            {{node(P) =:= node(AOld), P =:= AOld, P == AOld,
              P < AOld, AOld < P},
             map_state(M, P, E),
             ordered_set_state(T, P, E),
             global_registry_state(main, Registry, P, E),
             mnesia_state(maps:get(main, Mnesia), P, E)},
        ok = net_kernel:stop(),
        CstopA2 = erlang:system_info(creation),
        HstopA2 = erlang:phash2(P),

        Creation =
            {C0 =:= 0,
             Cm >= 4,
             CstopM =:= 0,
             Ca1 >= 4,
             CstopA1 =:= 0,
             Ca2 >= 4,
             Ca2 =/= Ca1,
             CstopA2 =:= 0,
             H0 =:= Hm andalso
             Hm =:= HstopM andalso
             HstopM =:= Ha1 andalso
             Ha1 =:= HstopA1 andalso
             HstopA1 =:= Ha2 andalso
             Ha2 =:= HstopA2},

        io:format("REPORT=~w~n",
                  [{Creation, PreActivation, Active, Stopped,
                    BeforeRestart, Restarted}])
    after
        stop_isolated_mnesia(),
        delete_global_registry(Registry, P, E)
    end,
    halt(0).

new_global_registry(P, E) ->
    Tags = [main, update_internal, update_external,
            delete_internal, delete_external],
    Initial =
        maps:from_list(
          [{{Tag, Key}, spawn_holder()} || Tag <- Tags,
                                         Key <- [internal, external]]),
    Registry =
        Initial#{{replacement, internal} => spawn_holder(),
                 {replacement, external} => spawn_holder()},
    lists:foreach(
      fun(Tag) ->
              yes = global:register_name(global_key(Tag, P),
                                         maps:get({Tag, internal}, Registry)),
              yes = global:register_name(global_key(Tag, E),
                                         maps:get({Tag, external}, Registry))
      end,
      Tags),
    Registry.

delete_global_registry(Registry, P, E) ->
    Tags = [main, update_internal, update_external,
            delete_internal, delete_external],
    lists:foreach(
      fun(Tag) ->
              ok = global:unregister_name(global_key(Tag, P)),
              ok = global:unregister_name(global_key(Tag, E))
      end,
      Tags),
    maps:foreach(fun(_Label, Holder) -> Holder ! stop end, Registry),
    ok.

spawn_holder() ->
    spawn(fun holder_loop/0).

holder_loop() ->
    receive
        stop -> ok
    end.

global_key(Tag, Identity) ->
    {identity_order_lifecycle, Tag, Identity}.

global_registry_state(Tag, Registry, P, E) ->
    ExpectedP = maps:get({Tag, internal}, Registry),
    ExpectedE = maps:get({Tag, external}, Registry),
    global_registry_state_with_expected(Tag, P, E, ExpectedP, ExpectedE).

global_registry_mutations(Registry, P, E) ->
    NewP = maps:get({replacement, internal}, Registry),
    NewE = maps:get({replacement, external}, Registry),

    yes = global:re_register_name(global_key(update_internal, P), NewP),
    UpdateP =
        global_registry_state_with_expected(update_internal, P, E, NewP,
                                            maps:get({update_internal,
                                                      external}, Registry)),
    yes = global:re_register_name(global_key(update_external, E), NewE),
    UpdateE =
        global_registry_state_with_expected(update_external, P, E,
                                            maps:get({update_external,
                                                      internal}, Registry),
                                            NewE),

    ok = global:unregister_name(global_key(delete_internal, P)),
    DeleteP =
        global_registry_state_with_expected(delete_internal, P, E, undefined,
                                            maps:get({delete_internal,
                                                      external}, Registry)),
    ok = global:unregister_name(global_key(delete_external, E)),
    DeleteE =
        global_registry_state_with_expected(delete_external, P, E,
                                            maps:get({delete_external,
                                                      internal}, Registry),
                                            undefined),
    {UpdateP, UpdateE, DeleteP, DeleteE}.

global_registry_state_with_expected(Tag, P, E, ExpectedP, ExpectedE) ->
    Names =
        [project_key(Identity, P, E) ||
            {identity_order_lifecycle, NameTag, Identity}
                <- global:registered_names(),
            NameTag =:= Tag],
    {P < E,
     lists:sort(Names),
     global_lookup_status(global_key(Tag, P), ExpectedP),
     global_lookup_status(global_key(Tag, E), ExpectedE)}.

global_lookup_status(Name, undefined) ->
    case global:whereis_name(Name) of
        undefined -> missing;
        _ -> unexpected
    end;
global_lookup_status(Name, Expected) ->
    case global:whereis_name(Name) of
        Expected -> expected;
        undefined -> missing;
        _ -> unexpected
    end.

start_isolated_mnesia() ->
    Dir =
        case os:getenv("DREAM_IDENTITY_MNESIA_DIR") of
            false -> erlang:error(missing_mnesia_scratch_directory);
            Value -> Value
        end,
    %% A disc-less schema is sufficient for these RAM copies. Pinning `dir`
    %% to harness-owned scratch still prevents an environment-level Mnesia
    %% setting from touching a developer database.
    ok = mnesia:start([{schema_location, ram}, {dir, Dir}]),
    false = mnesia:system_info(use_dir),
    ok.

stop_isolated_mnesia() ->
    case application:stop(mnesia) of
        ok -> ok;
        {error, {not_started, mnesia}} -> ok
    end,
    ok.

new_mnesia_tables(P, E) ->
    Tables =
        #{main => identity_order_mnesia_main,
          update_internal => identity_order_mnesia_update_internal,
          update_external => identity_order_mnesia_update_external,
          delete_internal => identity_order_mnesia_delete_internal,
          delete_external => identity_order_mnesia_delete_external},
    maps:foreach(
      fun(_Purpose, Tab) ->
              {atomic, ok} =
                  mnesia:create_table(
                    Tab,
                    [{type, ordered_set},
                     {ram_copies, [node()]},
                     {attributes, [key, value]}]),
              ok = mnesia:wait_for_tables([Tab], 5000),
              ok = mnesia:dirty_write(Tab, {Tab, P, internal}),
              ok = mnesia:dirty_write(Tab, {Tab, E, external})
      end,
      Tables),
    Tables.

mnesia_state(Tab, P, E) ->
    {P < E,
     bounded_projected_mnesia_rows(fun() -> mnesia_rows(Tab) end, P, E),
     bounded_projected_mnesia_rows(
       fun() -> mnesia:dirty_read(Tab, P) end, P, E),
     bounded_projected_mnesia_rows(
       fun() -> mnesia:dirty_read(Tab, E) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_first(Tab) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_last(Tab) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_next(Tab, P) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_next(Tab, E) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_prev(Tab, P) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_prev(Tab, E) end, P, E)}.

mnesia_mutations(Tables, P, E) ->
    UpdateP =
        bounded_mnesia_mutation(
          maps:get(update_internal, Tables),
          fun(Tab) -> mnesia:dirty_write(Tab, {Tab, P, internal_updated}) end,
          P, E),
    UpdateE =
        bounded_mnesia_mutation(
          maps:get(update_external, Tables),
          fun(Tab) -> mnesia:dirty_write(Tab, {Tab, E, external_updated}) end,
          P, E),
    DeleteP =
        bounded_mnesia_mutation(
          maps:get(delete_internal, Tables),
          fun(Tab) -> mnesia:dirty_delete(Tab, P) end,
          P, E),
    DeleteE =
        bounded_mnesia_mutation(
          maps:get(delete_external, Tables),
          fun(Tab) -> mnesia:dirty_delete(Tab, E) end,
          P, E),
    {UpdateP, UpdateE, DeleteP, DeleteE}.

bounded_mnesia_mutation(Tab, Mutation, P, E) ->
    case bounded_mnesia(
           fun() ->
                   Result = Mutation(Tab),
                   {Result, project_mnesia_rows(mnesia_rows(Tab), P, E)}
           end) of
        {ok, ResultAndRows} ->
            ResultAndRows;
        Boundary ->
            Boundary
    end.

mnesia_rows(Tab) ->
    mnesia_rows(Tab, mnesia:dirty_first(Tab), []).

mnesia_rows(_Tab, '$end_of_table', Acc) ->
    lists:reverse(Acc);
mnesia_rows(Tab, Key, Acc) ->
    Rows = mnesia:dirty_read(Tab, Key),
    mnesia_rows(Tab, mnesia:dirty_next(Tab, Key),
                lists:reverse(Rows, Acc)).

bounded_projected_mnesia_rows(Fun, P, E) ->
    case bounded_mnesia(Fun) of
        {ok, Rows} -> {ok, project_mnesia_rows(Rows, P, E)};
        Boundary -> Boundary
    end.

bounded_projected_mnesia_key(Fun, P, E) ->
    case bounded_mnesia(Fun) of
        {ok, Key} -> {ok, project_key(Key, P, E)};
        Boundary -> Boundary
    end.

bounded_mnesia(Fun) ->
    Parent = self(),
    Ref = make_ref(),
    {Pid, Monitor} =
        spawn_monitor(
          fun() ->
                  Result =
                      try Fun() of
                          Value -> {ok, Value}
                      catch
                          exit:{aborted, {node_not_running, _Node}} ->
                              {error, node_not_running};
                          exit:{aborted, {no_exists, _Operation}} ->
                              {error, no_exists}
                      end,
                  Parent ! {Ref, Result}
          end),
    receive
        {Ref, Result} ->
            true = erlang:demonitor(Monitor, [flush]),
            Result;
        {'DOWN', Monitor, process, Pid, Reason} ->
            erlang:error({unexpected_mnesia_failure, Reason})
    after ?MNESIA_OPERATION_TIMEOUT_MS ->
            exit(Pid, kill),
            receive
                {'DOWN', Monitor, process, Pid, Reason}
                    when Reason =:= killed;
                         Reason =:= normal;
                         Reason =:= noproc ->
                    drain_late_mnesia_result(Ref),
                    {error, timeout};
                {'DOWN', Monitor, process, Pid, Reason} ->
                    drain_late_mnesia_result(Ref),
                    erlang:error({unexpected_mnesia_cleanup_failure, Reason})
            after ?MNESIA_CLEANUP_TIMEOUT_MS ->
                    erlang:error(mnesia_worker_cleanup_timeout)
            end
    end.

drain_late_mnesia_result(Ref) ->
    receive
        {Ref, _Result} -> ok
    after 0 ->
            ok
    end.

project_mnesia_rows(Rows, P, E) ->
    [{project_key(K, P, E), V} || {_Tab, K, V} <- Rows].

new_ordered_set(P, E) ->
    T = ets:new(identity_order_lifecycle, [ordered_set]),
    true = ets:insert(T, [{P, internal}, {E, external}]),
    T.

map_state(M, P, E) ->
    Pairs = maps:to_list(M),
    Rebuilt = maps:from_list(Pairs),
    {P < E,
     project_pairs(Pairs, P, E),
     maps:find(P, M),
     maps:find(E, M),
     M =:= Rebuilt,
     M == Rebuilt,
     project_pairs(maps:to_list(maps:update(P, internal_updated, M)), P, E),
     project_pairs(maps:to_list(maps:update(E, external_updated, M)), P, E),
     project_pairs(maps:to_list(maps:put(P, internal_put, M)), P, E),
     project_pairs(maps:to_list(maps:put(E, external_put, M)), P, E),
     project_pairs(maps:to_list(maps:remove(P, M)), P, E),
     project_pairs(maps:to_list(maps:remove(E, M)), P, E)}.

ordered_set_state(T, P, E) ->
    {P < E,
     project_rows(ets:tab2list(T), P, E),
     project_rows(ets:lookup(T, P), P, E),
     project_rows(ets:lookup(T, E), P, E),
     project_key(ets:first(T), P, E),
     project_key(ets:last(T), P, E),
     project_key(ets:next(T, P), P, E),
     project_key(ets:next(T, E), P, E),
     project_key(ets:prev(T, P), P, E),
     project_key(ets:prev(T, E), P, E)}.

%% Mutable identity ordering makes clearing a valid cached physical path
%% observable. Keep the original transcript unchanged while requiring rejected
%% updates and successful immediate updates to preserve OTP's static stack.
check_ordered_update_cache(T, Counter, P, E) ->
    E = ets:prev(T, P),
    badarg = try ets:update_element(T, P, {0, invalid}) of
                 _ -> unexpected_success
             catch error:badarg -> badarg end,
    '$end_of_table' = ets:prev(T, E),
    E = ets:prev(T, P),
    true = ets:update_element(T, P, {2, internal_updated}),
    '$end_of_table' = ets:prev(T, E),
    E = ets:prev(Counter, P),
    1 = ets:update_counter(Counter, P, 1),
    '$end_of_table' = ets:prev(Counter, E),
    true = ets:delete(T),
    true = ets:delete(Counter),
    ok.

%% A chunked select, match_object or select_reverse leaves the static stack on
%% the path to the object after the one its walk stopped at, and a continuation
%% resumes from that stack while its top holds the continuation key
%% (traverse_forward, traverse_backwards, find_next and find_prev in
%% erl_db_tree.c). The table was built while E ordered before P, so E is the
%% root P's left child, and with P now ordered first next/prev of E and a
%% continuation after E answer from the stack. OTP's reverse continuations
%% cycle under the flipped order, so the walks take a bounded number of chunks.
ordered_chunk_stack(T, P, E) ->
    MS = [{'_', [], ['$_']}],
    K = fun(Key) -> project_key(Key, P, E) end,
    First = K(ets:first(T)),
    {Fwd, CFwd} = chunk(ets:select(T, MS, 1), P, E),
    FwdPrevE = K(ets:prev(T, E)),
    FwdNextP = K(ets:next(T, P)),
    FwdRest = continue_chunks(CFwd, 2, P, E),
    {Again, CAgain} = chunk(ets:select(T, MS, 1), P, E),
    AgainPrevP = K(ets:prev(T, P)),
    AgainRest = continue_chunks(CAgain, 3, P, E),
    Last = K(ets:last(T)),
    {Rev, CRev} = chunk(ets:select_reverse(T, MS, 1), P, E),
    RevNextE = K(ets:next(T, E)),
    RevRest = continue_chunks(CRev, 3, P, E),
    FirstAgain = K(ets:first(T)),
    {Match, _} = chunk(ets:match_object(T, '_', 1), P, E),
    MatchPrevE = K(ets:prev(T, E)),
    {First, Fwd, FwdPrevE, FwdNextP, FwdRest,
     Again, AgainPrevP, AgainRest,
     Last, Rev, RevNextE, RevRest,
     FirstAgain, Match, MatchPrevE}.

%% A full select/2, select_count/2 or match_object/2 over a partly bound key
%% walks back from beside the key's range (find_next_from_pb_key) and stops at
%% the first key below it, leaving the static stack on the path to the object
%% before that one (db_select_tree_common, db_select_count_tree_common and
%% traverse_backwards in erl_db_tree.c). The table was built while E ordered
%% before P, so the walk below the {range, _} keys stops at P with the stack on
%% E, and with P now ordered first next/prev of E answer from that stack.
%% After 1000 objects OTP traps and resumes without the end condition
%% (db_select_continue_tree), so a range of exactly 1000 keys walks on off the
%% table's start and leaves the stack empty: next/prev of E search afresh.
ordered_select_stack(T, TRounds, P, E) ->
    K = fun(Key) -> project_key(Key, P, E) end,
    Head = {{range, '_'}, '_'},
    Selected = project_rows(ets:select(T, [{Head, [], ['$_']}]), P, E),
    SelectNextE = K(ets:next(T, E)),
    Counted = ets:select_count(T, [{Head, [], [true]}]),
    CountPrevE = K(ets:prev(T, E)),
    Matched = project_rows(ets:match_object(T, Head), P, E),
    MatchNextE = K(ets:next(T, E)),
    RoundsSelected = length(ets:select(TRounds, [{Head, [], ['$_']}])),
    RoundsNextE = K(ets:next(TRounds, E)),
    RoundsCounted = ets:select_count(TRounds, [{Head, [], [true]}]),
    RoundsPrevE = K(ets:prev(TRounds, E)),
    {Selected, SelectNextE, Counted, CountPrevE, Matched, MatchNextE,
     {RoundsSelected, RoundsNextE, RoundsCounted, RoundsPrevE}}.

chunk('$end_of_table', _P, _E) ->
    {end_of_table, '$end_of_table'};
chunk({Rows, Cont}, P, E) ->
    {{project_rows(Rows, P, E), Cont =/= '$end_of_table'}, Cont}.

continue_chunks(_Cont, 0, _P, _E) ->
    [];
continue_chunks(Cont, N, P, E) ->
    {Page, Next} = chunk(ets:select(Cont), P, E),
    [Page | continue_chunks(Next, N - 1, P, E)].

ordered_set_mutations(TUpdateP, TUpdateE, TDeleteP, TDeleteE, P, E) ->
    UpdateP = ets:update_element(TUpdateP, P, {2, internal_updated}),
    UpdateE = ets:update_element(TUpdateE, E, {2, external_updated}),
    DeleteP = ets:delete(TDeleteP, P),
    DeleteE = ets:delete(TDeleteE, E),
    {{UpdateP, project_rows(ets:tab2list(TUpdateP), P, E)},
     {UpdateE, project_rows(ets:tab2list(TUpdateE), P, E)},
     {DeleteP, project_rows(ets:tab2list(TDeleteP), P, E)},
     {DeleteE, project_rows(ets:tab2list(TDeleteE), P, E)}}.

project_pairs(Pairs, P, E) ->
    [{project_key(K, P, E), V} || {K, V} <- Pairs].

project_rows(Rows, P, E) ->
    [{project_key(K, P, E), V} || {K, V} <- Rows].

project_key('$end_of_table', _P, _E) ->
    end_of_table;
project_key(K, P, _E) when K =:= P ->
    internal;
project_key(K, _P, E) when K =:= E ->
    external;
project_key({range, _} = K, _P, _E) ->
    K;
project_key(K, _P, _E) ->
    erlang:error({unexpected_identity_key, K}).

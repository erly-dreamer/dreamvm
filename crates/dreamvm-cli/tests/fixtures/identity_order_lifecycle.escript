#!/usr/bin/env escript
%%! -noshell
-mode(compile).

%% Pinned-OTP characterization for ADR 0040. Keep every reported value stable:
%% raw pids and node creations vary between runs, so this probe projects keys
%% to semantic labels and reports only creation predicates.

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
    M = #{P => internal, E => external},
    T = new_ordered_set(P, E),
    TUpdateP = new_ordered_set(P, E),
    TUpdateE = new_ordered_set(P, E),
    TDeleteP = new_ordered_set(P, E),
    TDeleteE = new_ordered_set(P, E),

    PreActivation =
        {map_state(M, P, E), ordered_set_state(T, P, E)},

    {ok, _} = net_kernel:start([anode, shortnames]),
    Ca1 = erlang:system_info(creation),
    Ha1 = erlang:phash2(P),
    Active =
        {map_state(M, P, E),
         ordered_set_state(T, P, E),
         ordered_set_mutations(TUpdateP, TUpdateE,
                               TDeleteP, TDeleteE, P, E)},

    AnodeBytes = term_to_binary(P),
    ok = net_kernel:stop(),
    CstopA1 = erlang:system_info(creation),
    HstopA1 = erlang:phash2(P),
    Stopped =
        {map_state(M, P, E), ordered_set_state(T, P, E)},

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
         ordered_set_state(T, P, E)},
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
                BeforeRestart, Restarted}]),
    halt(0).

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
project_key(K, _P, _E) ->
    erlang:error({unexpected_identity_key, K}).

%% Term order and identity of local funs (dream_fun_term_order_diff). ERTS
%% orders funs by their entries' module name, index and old_uniq, then free
%% variables, and two loads of the same code share one fun entry. The probe
%% loads the zeta module before alpha's and observes the funs' term order:
%% alpha sorts before zeta.
-module(fun_order_probe).
-export([run/2]).

-define(GEN, convergence_fun_gen).

run(V1, V2) ->
    {module, fun_order_zeta} = code:ensure_loaded(fun_order_zeta),
    {module, fun_order_alpha} = code:ensure_loaded(fun_order_alpha),
    Z = fun_order_zeta:constant(),
    A = fun_order_alpha:constant(),
    C1 = fun_order_alpha:closing(1),
    C2 = fun_order_alpha:closing(2),
    row(modules_by_name, lists:sort([Z, A]) =:= [A, Z]),
    row(index_within_module, A < C1),
    row(free_variables, {C1 < C2, C1 =:= fun_order_alpha:closing(1)}),

    {ok, B1} = file:read_file(V1),
    {ok, B2} = file:read_file(V2),
    {module, ?GEN} = code:load_binary(?GEN, "convergence_fun_gen.beam", B1),
    G1 = ?GEN:make_local(),
    %% The same code again: generation 1 becomes old code.
    {module, ?GEN} = code:load_binary(?GEN, "convergence_fun_gen.beam", B1),
    G1again = ?GEN:make_local(),
    row(same_code_is_one_entry, {G1 =:= G1again, G1 == G1again, order(G1, G1again)}),
    row(same_code_hashes_alike,
        {erlang:phash2(G1) =:= erlang:phash2(G1again),
         erlang:phash2(G1, 1 bsl 32) =:= erlang:phash2(G1again, 1 bsl 32)}),
    Set = ets:new(fun_set, [set]),
    true = ets:insert(Set, {G1, one}),
    row(same_code_set_lookup, ets:lookup(Set, G1again)),
    row(same_code_map_key, maps:find(G1again, #{G1 => one})),
    row(same_code_usort, length(lists:usort([G1, G1again]))),
    true = code:soft_purge(?GEN),
    row(first_generation_fun_after_purge, G1()),
    {module, ?GEN} = code:load_binary(?GEN, "convergence_fun_gen.beam", B2),
    G2 = ?GEN:make_local(),
    row(other_code_by_old_uniq, {order(G1, G2), order(G2, G1again)}),
    row(other_code_is_not_equal, {G1 =:= G2, G1 == G2}),
    row(funs_after_reload, {G1(), G1again(), G2()}),
    Wire = term_to_binary(G1),

    _ = code:purge(?GEN),
    true = code:delete(?GEN),
    _ = code:purge(?GEN),
    %% `Wire` now decodes to a fun whose code is gone, which still orders by its
    %% entry and is the same fun as before.
    W = binary_to_term(Wire),
    row(purged_wire_fun_by_module_name, lists:sort([Z, W, A]) =:= [W, A, Z]),
    row(purged_wire_fun_is_its_entry, {W =:= G1, W =:= G1again, order(W, G2)}),
    %% phash2 hashes a local fun's entry and free variables, as make_hash2 does.
    row(phash2_by_entry, [erlang:phash2(F) || F <- [A, C1, Z, G1, G2, W]]),
    T = ets:new(fun_order, [ordered_set]),
    true = ets:insert(T, [{Z, z}, {C2, c2}, {A, a}, {C1, c1}, {W, w}, {G2, g2}]),
    row(ordered_set_keys, [Tag || {_, Tag} <- ets:tab2list(T)]),
    row(ordered_set_lookup, [ets:lookup_element(T, K, 2) || K <- [A, Z, C1, G1again]]),
    row(ordered_set_next, ets:lookup_element(T, ets:next(T, C2), 2)),
    on_load_funs(filename:dirname(V1)),
    ok.

%% An on_load that makes funs of code whose first load was purged: its funs
%% share that load's fun entry and run the code being loaded.
on_load_funs(Dir) ->
    {ok, O1} = file:read_file(filename:join(Dir, "fun_order_onload_v1.beam")),
    {ok, O2} = file:read_file(filename:join(Dir, "fun_order_onload_v2.beam")),
    Load = fun(B) -> code:load_binary(fun_order_onload, "fun_order_onload.beam", B) end,
    {module, _} = Load(O1),
    {module, _} = Load(O2),
    true = code:soft_purge(fun_order_onload),
    Reloaded = Load(O1),
    row(on_load_funs_of_a_purged_entry,
        {Reloaded, persistent_term:get(fun_order_onload, none),
         fun_order_onload:generation()}),
    _ = code:purge(fun_order_onload),
    _ = code:delete(fun_order_onload),
    _ = code:purge(fun_order_onload),
    ok.

order(X, Y) when X < Y -> lt;
order(X, Y) when X > Y -> gt;
order(_, _) -> eq.

row(Tag, Value) ->
    %% ~0p keeps every result on one line: a wrapped continuation line would
    %% be discarded by the consumer's row projection and hide changed data.
    io:format("~s|~0p~n", [Tag, Value]).

%% Term order and identity of local funs (dream_fun_term_order_diff). ERTS
%% orders funs by their entries' module name, index and old_uniq, then free
%% variables, and two loads of the same code share one fun entry. The zeta
%% module loads, and its name is interned, before alpha's, so neither load
%% order nor atom index gives name order.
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
    T = ets:new(fun_order, [ordered_set]),
    true = ets:insert(T, [{Z, z}, {C2, c2}, {A, a}, {C1, c1}, {W, w}, {G2, g2}]),
    row(ordered_set_keys, [Tag || {_, Tag} <- ets:tab2list(T)]),
    row(ordered_set_lookup, [ets:lookup_element(T, K, 2) || K <- [A, Z, C1, G1again]]),
    row(ordered_set_next, ets:lookup_element(T, ets:next(T, C2), 2)),
    ok.

order(X, Y) when X < Y -> lt;
order(X, Y) when X > Y -> gt;
order(_, _) -> eq.

row(Tag, Value) ->
    io:format("~s|~p~n", [Tag, Value]).

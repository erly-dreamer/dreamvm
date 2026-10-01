%% Differential oracle for BEAM map term ordering.
%%
%% BEAM orders two maps by size first, then by their key sets in ascending
%% term order, then by values in ascending key order. Keys compare in the
%% exact order (a numerically-equal integer before the float); values inherit
%% the caller's arithmetic/exact mode.
%%
%% `run/0` returns a flat `[{ProbeName, Value}]` list whose values are
%% booleans, small integers, atoms, and lists of those. `expected/0` is what
%% OTP 29.0.5 -- the version pinned in `mise.toml` -- returned for `run/0`.
%% `check/0` compares them and returns `ok` or `{mismatch, [...]}` naming
%% every probe that differs, so one call is the whole differential.
%%
%% Every probe that would otherwise return a map returns `sig/1` of it
%% instead: the key list in ascending term order paired with the values in
%% that same order. A signature never depends on internal map layout, so a VM
%% whose map iteration order differs from OTP's still produces comparable
%% output.
%%
%% Term ordering reaches `<`, `=<`, `>`, `>=`, `==`, `/=`, `lists:sort/1,2`,
%% `lists:max/min`, `lists:merge`, `ordsets`, `gb_trees`, `gb_sets`, and ETS
%% `ordered_set` iteration; the probes below drive each of those through the
%% same comparator.
-module(map_term_order_diff).

-export([run/0, expected/0, check/0]).

%% Order-independent signature of one map: keys ascending, then the values
%% in that key order. `lists:sort/1` on the key list is the same on any
%% conforming VM, so the signature never depends on internal map layout.
sig(M) ->
    Ks = lists:sort(maps:keys(M)),
    {Ks, [maps:get(K, M) || K <- Ks]}.

sigs(Ms) ->
    [sig(M) || M <- Ms].

%% Distinct atoms listed in the reverse of their name order, so a VM that
%% leaked an atom-table or intern index into map comparison disagrees with a
%% VM that uses atom name order.
reverse_listed() ->
    [zz_mtod, yy_mtod, xx_mtod, ww_mtod, vv_mtod, uu_mtod, tt_mtod, ss_mtod,
     rr_mtod, qq_mtod, pp_mtod, oo_mtod, nn_mtod, mm_mtod, ll_mtod, kk_mtod,
     jj_mtod, ii_mtod, hh_mtod, gg_mtod, ff_mtod, ee_mtod, dd_mtod, cc_mtod,
     bb_mtod, aa_mtod].

run() ->
    lists:append([
        brief_probes(),
        equal_size_different_keys(),
        atom_name_order(),
        mixed_type_keys(),
        numeric_keys(),
        nested_maps(),
        maps_as_keys(),
        shuffled_sort(),
        ordsets_probes(),
        gb_probes(),
        ets_probes(),
        large_map_probes(),
        operator_probes()
    ]).

%% Compare `run/0` against the pinned OTP 29.0.5 result.
%%
%% Probe names are matched explicitly rather than by position, so adding or
%% reordering a probe without updating `expected/0` reports the drift instead
%% of quietly skipping the misaligned entries.
check() ->
    Actual = run(),
    Expected = expected(),
    case [N || {N, _} <- Expected] -- [N || {N, _} <- Actual] of
        [] -> compare_probes(Expected, Actual);
        Missing -> {missing_expectations, Missing}
    end.

compare_probes(Expected, Actual) ->
    case [{Name, Want, element(2, lists:keyfind(Name, 1, Actual))}
          || {Name, Want} <- Expected,
             lists:keyfind(Name, 1, Actual) =/= {Name, Want}] of
        [] when length(Expected) =:= length(Actual) -> ok;
        [] -> {unexpected_probes, length(Actual) - length(Expected)};
        Diffs -> {mismatch, Diffs}
    end.

%% --- the six probes the defect report measured ---------------------------

brief_probes() ->
    [{p1_a9_lt_b1, #{a => 9} < #{b => 1}},
     {p2_value_by_key_order, cmp(#{a => 1, b => 9}, #{a => 2, b => 1})},
     {p3_sort, sigs(lists:sort([#{b => 1}, #{a => 9}]))},
     {p4_ordsets, sigs(ordsets:from_list([#{b => 1}, #{a => 9}]))},
     {p5_z_lt_ab, #{z => 1} < #{a => 1, b => 2}},
     {p6_a1_lt_a2, #{a => 1} < #{a => 2}}].

%% --- equal size, different keys ------------------------------------------

equal_size_different_keys() ->
    [{e1, cmp(#{a => 1}, #{b => 1})},
     {e2, cmp(#{b => 1}, #{a => 1})},
     {e3, cmp(#{a => 1, c => 1}, #{a => 1, b => 1})},
     {e4, cmp(#{a => 1, b => 1}, #{a => 1, c => 1})},
     %% Smallest key of the symmetric difference decides, even when the
     %% larger keys point the other way.
     {e5, cmp(#{a => 1, z => 1}, #{b => 1, c => 1})},
     {e6, cmp(#{b => 1, c => 1}, #{a => 1, z => 1})},
     %% Key difference outranks every value difference.
     {e7, cmp(#{a => 999, c => 0}, #{a => 0, b => 999})},
     %% Values decide only when the key sets match, and the smallest key
     %% with differing values wins.
     {e8, cmp(#{a => 1, b => 9}, #{a => 2, b => 1})},
     {e9, cmp(#{a => 1, b => 1}, #{a => 1, b => 2})},
     {e10, cmp(#{a => 1, b => 1, c => 9}, #{a => 1, b => 2, c => 0})},
     {e11, cmp(#{a => 1, b => 1}, #{a => 1, b => 1})},
     {e12, cmp(#{}, #{})},
     {e13, cmp(#{}, #{a => 1})},
     {e14, cmp(#{a => 1}, #{a => 1, b => 2})}].

%% --- atom keys: name order, never intern order ---------------------------

atom_name_order() ->
    Atoms = reverse_listed(),
    Singles = [#{A => 1} || A <- Atoms],
    Pairs = [#{shared_mtod => 0, A => 1} || A <- Atoms],
    [{a1_singles_sorted, [K || {[K], _} <- sigs(lists:sort(Singles))]},
     {a2_pairs_sorted, [Ks || {Ks, _} <- sigs(lists:sort(Pairs))]},
     %% Ordering singleton maps must agree with ordering the bare atom keys:
     %% one atom order, whichever surface asks for it.
     {a3_matches_bare_atom_order,
      [cmp(#{X => 1}, #{Y => 1}) || X <- Atoms, Y <- Atoms]
          =:= [three_way(X, Y) || X <- Atoms, Y <- Atoms]},
     %% A value difference under the name-smallest shared key wins over a
     %% value difference under a later key.
     {a4_value_by_key_order,
      cmp(#{aa_mtod => 1, zz_mtod => 9}, #{aa_mtod => 2, zz_mtod => 0})},
     {a5_value_later_key,
      cmp(#{aa_mtod => 1, zz_mtod => 9}, #{aa_mtod => 1, zz_mtod => 0})}].

%% --- mixed-type keys ------------------------------------------------------
%%
%% Term order across types: number < atom < reference < fun < port < pid <
%% tuple < map < nil < list < bitstring.

mixed_type_keys() ->
    M1 = #{1 => a, atom_mtod => b, <<"bin">> => c, {t} => d, [l] => e},
    M2 = #{1 => a, atom_mtod => b, <<"bin">> => c, {t} => d, [z] => e},
    M3 = #{2 => a, atom_mtod => b, <<"bin">> => c, {t} => d, [l] => e},
    [{m1_keys_sorted, lists:sort(maps:keys(M1))},
     {m2_list_key_decides, cmp(M1, M2)},
     {m3_number_key_decides, cmp(M1, M3)},
     %% One key per rank; the first differing rank decides.
     {m4_rank_ladder,
      [cmp(#{K1 => 0}, #{K2 => 0})
       || K1 <- rank_keys(), K2 <- rank_keys()]},
     {m5_sorted_singleton_keys,
      [K || {[K], _} <- sigs(lists:sort([#{K => 0} || K <- rank_keys()]))]}].

rank_keys() ->
    [7, foo_mtod, {tup}, #{k => v}, [], [1], <<"b">>].

%% --- integer / float keys -------------------------------------------------
%%
%% Map key order is the EXACT order: a numerically-equal integer sorts before
%% the float. `<` on the maps themselves is the arithmetic order.

numeric_keys() ->
    [{n1_int_float_key_cmp, erts_internal:cmp_term(#{1 => a}, #{1.0 => a})},
     {n2_int_float_key_lt, #{1 => a} < #{1.0 => a}},
     {n3_both_keys_present, length(maps:keys(#{1 => a, 1.0 => b}))},
     {n4_both_keys_sorted_first_is_int,
      is_integer(hd(lists:sort(maps:keys(#{1 => a, 1.0 => b}))))},
     %% Values still use the ambient arithmetic order for `<`.
     {n5_value_int_float_lt, #{k => 1} < #{k => 1.0}},
     {n6_value_int_float_cmp, erts_internal:cmp_term(#{k => 1}, #{k => 1.0})},
     {n7_float_key_order, cmp(#{1.5 => a}, #{2.5 => a})},
     {n8_negative_zero_key, erts_internal:cmp_term(#{-0.0 => a}, #{0.0 => a})}].

%% --- nesting ---------------------------------------------------------------

nested_maps() ->
    [{d1, cmp(#{a => #{x => 1}}, #{a => #{y => 1}})},
     {d2, cmp(#{a => #{x => 1}}, #{a => #{x => 2}})},
     {d3, cmp(#{a => #{x => #{p => 1}}}, #{a => #{x => #{q => 1}}})},
     {d4, cmp(#{a => [#{x => 1}]}, #{a => [#{y => 0}]})},
     {d5, cmp(#{a => {#{x => 1}}}, #{a => {#{y => 0}}})},
     {d6_sorted_inner_keys,
      [maps:keys(V) || {[a], [V]} <-
           sigs(lists:sort([#{a => #{z => 1}}, #{a => #{b => 2}}]))]}].

maps_as_keys() ->
    [{k1, cmp(#{#{x => 1} => v}, #{#{y => 1} => v})},
     {k2, cmp(#{#{x => 1} => v}, #{#{x => 2} => v})},
     {k3, cmp(#{#{x => 1} => 1}, #{#{x => 1} => 2})},
     {k4, cmp(#{#{a => 1, b => 2} => v}, #{#{a => 1} => v})},
     {k5_sorted_inner_keys,
      [maps:keys(K) || {[K], _} <-
           sigs(lists:sort([#{#{z => 1} => v}, #{#{a => 1} => v}]))]}].

%% --- sorting a shuffled corpus --------------------------------------------

corpus() ->
    [#{b => 1},
     #{a => 9},
     #{z => 1},
     #{a => 1, b => 2},
     #{a => 1},
     #{a => 2},
     #{},
     #{a => 1, c => 0},
     #{b => 0, c => 0},
     #{1 => x},
     #{atom_mtod => x},
     #{<<"k">> => x},
     #{aa_mtod => 1, zz_mtod => 9},
     #{aa_mtod => 2, zz_mtod => 0},
     #{a => #{x => 1}},
     #{a => #{y => 0}}].

%% The corpus in sorted order, as signatures. Every ordered container below
%% is pinned against this one list.
sorted_corpus() ->
    sigs(lists:sort(corpus())).

shuffled_sort() ->
    C = corpus(),
    Rotations = [rotate(N, C) || N <- lists:seq(0, length(C) - 1)],
    [{s1_sorted, sorted_corpus()},
     {s2_rotations_agree,
      lists:all(fun(R) -> sigs(lists:sort(R)) =:= sorted_corpus() end,
                Rotations)},
     {s3_reverse_agrees, sigs(lists:sort(lists:reverse(C))) =:= sorted_corpus()},
     {s4_max, sig(lists:max(C))},
     {s5_min, sig(lists:min(C))},
     {s6_merge,
      sigs(lists:merge(lists:sort([#{a => 9}, #{c => 1}]),
                       lists:sort([#{b => 1}, #{d => 1}])))},
     {s7_usort_len, length(lists:usort(C ++ C))}].

rotate(0, L) -> L;
rotate(N, [H | T]) -> rotate(N - 1, T ++ [H]).

ordsets_probes() ->
    S = ordsets:from_list(corpus()),
    [{o1_agrees_with_sort, sigs(S) =:= sorted_corpus()},
     {o2_is_set, ordsets:is_set(S)},
     {o3_union,
      sigs(ordsets:union(ordsets:from_list([#{b => 1}, #{a => 9}]),
                         ordsets:from_list([#{c => 1}, #{a => 9}])))},
     {o4_subtract,
      sigs(ordsets:subtract(ordsets:from_list([#{b => 1}, #{a => 9}]),
                            ordsets:from_list([#{a => 9}])))}].

gb_probes() ->
    T = lists:foldl(fun(M, Acc) -> gb_trees:enter(M, ok, Acc) end,
                    gb_trees:empty(), corpus()),
    S = lists:foldl(fun(M, Acc) -> gb_sets:add(M, Acc) end,
                    gb_sets:empty(), corpus()),
    [{g1_tree_agrees_with_sort, sigs(gb_trees:keys(T)) =:= sorted_corpus()},
     {g2_tree_smallest, sig(element(1, gb_trees:smallest(T)))},
     {g3_tree_largest, sig(element(1, gb_trees:largest(T)))},
     {g4_set_agrees_with_sort, sigs(gb_sets:to_list(S)) =:= sorted_corpus()}].

ets_probes() ->
    Tab = ets:new(map_term_order_diff, [ordered_set]),
    [ets:insert(Tab, {M, ok}) || M <- corpus()],
    Keys = [K || {K, _} <- ets:tab2list(Tab)],
    First = ets:first(Tab),
    Last = ets:last(Tab),
    Next = ets:next(Tab, First),
    ets:delete(Tab),
    PatternTab = ets:new(map_term_order_patterns, [bag]),
    ets:insert(PatternTab, [{repeat_key, red, red},
                            {repeat_key, red, blue},
                            {nested_key,
                             #{{key, '$256'} => #{x => 1, y => 9}, extra => 0},
                             1},
                            {nested_key, #{{key, '$256'} => #{x => 2}}, 3}]),
    Repeated = ets:match_object(PatternTab,
                                {repeat_key, '$1', '$1'}),
    Nested = ets:match_object(PatternTab,
                              {nested_key,
                               #{{key, '$256'} => #{x => '$1'}}, '$1'}),
    ets:delete(PatternTab),
    NavigationTab = ets:new(map_term_order_navigation, [ordered_set]),
    ets:insert(NavigationTab, [{1, one}, {2, two}, {3, three}]),
    ReverseNavigation = {ets:last(NavigationTab),
                         ets:prev(NavigationTab, 3),
                         ets:prev(NavigationTab, 2.5),
                         ets:next(NavigationTab, 1.0),
                         ets:prev(NavigationTab, 1.0),
                         ets:next(NavigationTab, 0)},
    ets:delete(NavigationTab),
    HashTab = ets:new(map_term_order_hash_navigation, [set]),
    ets:insert(HashTab, [{1, one}, {2, two}]),
    HashFirst = ets:first(HashTab),
    MissingPrevious = try ets:prev(HashTab, missing_navigation_key) of
                          _ -> unexpected_key
                      catch error:badarg -> badarg
                      end,
    HashNavigation = {ets:last(HashTab) =:= HashFirst,
                      ets:prev(HashTab, HashFirst) =:= ets:next(HashTab, HashFirst),
                      MissingPrevious},
    ets:delete(HashTab),
    [{t1_iteration_agrees_with_sort, sigs(Keys) =:= sorted_corpus()},
     {t2_first, sig(First)},
     {t3_last, sig(Last)},
     {t4_next, sig(Next)},
     {t5_match_repeated_variable, Repeated =:= [{repeat_key, red, red}]},
     {t6_match_nested_map_subset,
      Nested =:= [{nested_key,
                  #{{key, '$256'} => #{x => 1, y => 9}, extra => 0},
                  1}]},
     {t7_reverse_absent_and_numeric_navigation, ReverseNavigation},
     {t8_hash_navigation_aliases_and_missing_anchor, HashNavigation}].

%% --- large maps take the hash-array representation ------------------------

big(Extra) ->
    maps:from_list([{N, N} || N <- lists:seq(1, 40)] ++ Extra).

big_atoms(Skip) ->
    maps:from_list([{A, 1} || A <- reverse_listed() -- [Skip]]
                   ++ [{filler_mtod, 0}]).

large_map_probes() ->
    A = big([{extra_a_mtod, 1}]),
    B = big([{extra_b_mtod, 1}]),
    C = big([{extra_a_mtod, 2}]),
    [{l1_size, maps:size(A)},
     {l2_key_decides, cmp(A, B)},
     {l3_value_decides, cmp(A, C)},
     {l4_equal, cmp(A, A)},
     {l5_size_first, cmp(big([]), A)},
     {l6_atom_keys, cmp(big_atoms(aa_mtod), big_atoms(zz_mtod))},
     {l7_sorted_extras,
      [{K, maps:get(K, M)}
       || M <- lists:sort([B, C, A]),
          K <- [hd(lists:sort(maps:keys(M) -- lists:seq(1, 40)))]]},
     %% 32 entries is the flat/hash boundary in both VMs.
     {l8_boundary,
      cmp(maps:from_list([{N, N} || N <- lists:seq(1, 32)]),
          maps:from_list([{N, N} || N <- lists:seq(1, 33)]))},
     {l9_hash_vs_flat_same_keys,
      cmp(maps:from_list([{N, N} || N <- lists:seq(1, 33)]),
          maps:from_list([{N, N} || N <- lists:seq(1, 33)]))}].

%% --- the comparison operators themselves ----------------------------------

operator_probes() ->
    A = #{a => 9},
    B = #{b => 1},
    [{c1_lt, A < B},
     {c2_le, A =< B},
     {c3_gt, A > B},
     {c4_ge, A >= B},
     {c5_eq, A == B},
     {c6_ne, A /= B},
     {c7_exact_eq, A =:= B},
     {c8_max, sig(max(A, B))},
     {c9_min, sig(min(A, B))},
     {c10_self_eq, A == #{a => 9}},
     {c11_self_le, A =< #{a => 9}},
     {c12_self_ge, A >= #{a => 9}}].

%% Three-way comparison as a plain atom, so a mismatch reads directly.
%%
%% Deliberately built from the comparison OPERATORS rather than from
%% `erts_internal:cmp_term/2`. For two equal-size flat maps in the exact mode
%% cmp_term uses, C BEAM takes an equality-only shortcut
%% (`erts_cmp_compound`'s `if (exact) ... goto term_array`) that compares the
%% stored key tuple and the stored value array positionally. Flat maps store
%% their atom run in atom-table-index order, so that sign depends on the
%% VM's intern history: OTP's own `cmp_term/2` can disagree with OTP's `<` on
%% the same pair. The operators, `lists:sort/1`, `ordsets`, `gb_trees`, and
%% ETS `ordered_set` all take the order-faithful path, which is the behaviour
%% this oracle pins.
cmp(A, B) -> three_way(A, B).

three_way(A, B) when A < B -> lt;
three_way(A, B) when A > B -> gt;
three_way(_, _) -> eq.

%% What OTP 29.0.5 returned for `run/0`. Regenerate only against a deliberate
%% OTP bump (ADR 0008); never edit a value to match a DREAM result.
expected() ->
    [{p1_a9_lt_b1, true},
     {p2_value_by_key_order, lt},
     {p3_sort, [{[a], [9]}, {[b], [1]}]},
     {p4_ordsets, [{[a], [9]}, {[b], [1]}]},
     {p5_z_lt_ab, true},
     {p6_a1_lt_a2, true},

     {e1, lt}, {e2, gt}, {e3, gt}, {e4, lt}, {e5, lt}, {e6, gt}, {e7, gt},
     {e8, lt}, {e9, lt}, {e10, lt}, {e11, eq}, {e12, eq}, {e13, lt},
     {e14, lt},

     {a1_singles_sorted,
      [aa_mtod, bb_mtod, cc_mtod, dd_mtod, ee_mtod, ff_mtod, gg_mtod, hh_mtod,
       ii_mtod, jj_mtod, kk_mtod, ll_mtod, mm_mtod, nn_mtod, oo_mtod, pp_mtod,
       qq_mtod, rr_mtod, ss_mtod, tt_mtod, uu_mtod, vv_mtod, ww_mtod, xx_mtod,
       yy_mtod, zz_mtod]},
     {a2_pairs_sorted,
      [[aa_mtod, shared_mtod], [bb_mtod, shared_mtod], [cc_mtod, shared_mtod],
       [dd_mtod, shared_mtod], [ee_mtod, shared_mtod], [ff_mtod, shared_mtod],
       [gg_mtod, shared_mtod], [hh_mtod, shared_mtod], [ii_mtod, shared_mtod],
       [jj_mtod, shared_mtod], [kk_mtod, shared_mtod], [ll_mtod, shared_mtod],
       [mm_mtod, shared_mtod], [nn_mtod, shared_mtod], [oo_mtod, shared_mtod],
       [pp_mtod, shared_mtod], [qq_mtod, shared_mtod], [rr_mtod, shared_mtod],
       [shared_mtod, ss_mtod], [shared_mtod, tt_mtod], [shared_mtod, uu_mtod],
       [shared_mtod, vv_mtod], [shared_mtod, ww_mtod], [shared_mtod, xx_mtod],
       [shared_mtod, yy_mtod], [shared_mtod, zz_mtod]]},
     {a3_matches_bare_atom_order, true},
     {a4_value_by_key_order, lt},
     {a5_value_later_key, gt},

     {m1_keys_sorted, [1, atom_mtod, {t}, [l], <<"bin">>]},
     {m2_list_key_decides, lt},
     {m3_number_key_decides, lt},
     {m4_rank_ladder,
      [eq, lt, lt, lt, lt, lt, lt,
       gt, eq, lt, lt, lt, lt, lt,
       gt, gt, eq, lt, lt, lt, lt,
       gt, gt, gt, eq, lt, lt, lt,
       gt, gt, gt, gt, eq, lt, lt,
       gt, gt, gt, gt, gt, eq, lt,
       gt, gt, gt, gt, gt, gt, eq]},
     {m5_sorted_singleton_keys, [7, foo_mtod, {tup}, #{k => v}, [], [1], <<"b">>]},

     {n1_int_float_key_cmp, -1},
     {n2_int_float_key_lt, true},
     {n3_both_keys_present, 2},
     {n4_both_keys_sorted_first_is_int, true},
     {n5_value_int_float_lt, false},
     {n6_value_int_float_cmp, -1},
     {n7_float_key_order, lt},
     {n8_negative_zero_key, -1},

     {d1, lt}, {d2, lt}, {d3, lt}, {d4, lt}, {d5, lt},
     {d6_sorted_inner_keys, [[b], [z]]},

     {k1, lt}, {k2, lt}, {k3, lt}, {k4, gt},
     {k5_sorted_inner_keys, [[a], [z]]},

     {s1_sorted,
      [{[], []},
       {[1], [x]},
       {[a], [1]},
       {[a], [2]},
       {[a], [9]},
       {[a], [#{x => 1}]},
       {[a], [#{y => 0}]},
       {[atom_mtod], [x]},
       {[b], [1]},
       {[z], [1]},
       {[<<"k">>], [x]},
       {[a, b], [1, 2]},
       {[a, c], [1, 0]},
       {[aa_mtod, zz_mtod], [1, 9]},
       {[aa_mtod, zz_mtod], [2, 0]},
       {[b, c], [0, 0]}]},
     {s2_rotations_agree, true},
     {s3_reverse_agrees, true},
     {s4_max, {[b, c], [0, 0]}},
     {s5_min, {[], []}},
     {s6_merge, [{[a], [9]}, {[b], [1]}, {[c], [1]}, {[d], [1]}]},
     {s7_usort_len, 16},

     {o1_agrees_with_sort, true},
     {o2_is_set, true},
     {o3_union, [{[a], [9]}, {[b], [1]}, {[c], [1]}]},
     {o4_subtract, [{[b], [1]}]},

     {g1_tree_agrees_with_sort, true},
     {g2_tree_smallest, {[], []}},
     {g3_tree_largest, {[b, c], [0, 0]}},
     {g4_set_agrees_with_sort, true},

     {t1_iteration_agrees_with_sort, true},
     {t2_first, {[], []}},
     {t3_last, {[b, c], [0, 0]}},
     {t4_next, {[1], [x]}},
     {t5_match_repeated_variable, true},
     {t6_match_nested_map_subset, true},
     {t7_reverse_absent_and_numeric_navigation, {3, 2, 2, 2, '$end_of_table', 1}},
     {t8_hash_navigation_aliases_and_missing_anchor, {true, true, badarg}},

     {l1_size, 41},
     {l2_key_decides, lt},
     {l3_value_decides, lt},
     {l4_equal, eq},
     {l5_size_first, lt},
     {l6_atom_keys, gt},
     {l7_sorted_extras,
      [{extra_a_mtod, 1}, {extra_a_mtod, 2}, {extra_b_mtod, 1}]},
     {l8_boundary, lt},
     {l9_hash_vs_flat_same_keys, eq},

     {c1_lt, true},
     {c2_le, true},
     {c3_gt, false},
     {c4_ge, false},
     {c5_eq, false},
     {c6_ne, true},
     {c7_exact_eq, false},
     {c8_max, {[b], [1]}},
     {c9_min, {[a], [9]}},
     {c10_self_eq, true},
     {c11_self_le, true},
     {c12_self_ge, true}].

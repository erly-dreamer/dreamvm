%% Compound-key map query and exact-equality corpus for the OTP differential.
%%
%% Every line printed here must be byte-identical on OTP and DREAM. Only
%% results are printed, never pids, references or funs, so the output does not
%% depend on the engine's identity encodings.
-module(map_query_corpus).
-export([main/0, loops/0, lit_flat/0, lit_hamt/0, query_loops/1, noop2/2]).

%% Keys are rebuilt on every call so resident copies never share words with
%% module literals or with a previous round.
keys() ->
    Big = 1 bsl 70,
    Bin = binary:copy(<<"x">>, 100),
    [1, 1.0, 0, 0.0, -0.0, Big, -Big, float(Big),
     <<"abc">>, Bin, binary:part(Bin, 3, 40), <<1:3>>, <<1:3, 7:5>>,
     "str", [1 | 2], [a, b | c], [],
     {}, {1, 2.0}, {1.0, 2}, {{1, a}, [b]}, {x, {1, 2.0, "s"}},
     #{1 => x}, #{1.0 => x}, lit_hamt_key(),
     self(), local_ref_key(), fun erlang:abs/1, fun(X) -> X end,
     erlang:list_to_port("#Port<0.0>"), external_pid(), atom_key(),
     <<>>, {<<"abc">>, <<1:3>>}].

extra() ->
    [nokey, 2, 2.0, {1, 2}, "stq", <<"abd">>, <<2:3>>, [1 | 3], #{1 => y},
     {1, 2.0, 3}, {{1, a}, [c]}, lists:seq(1, 3), -1, 1 bsl 71,
     binary:copy(<<"x">>, 99)].

local_ref_key() ->
    case get(corpus_ref) of
        undefined -> R = make_ref(), put(corpus_ref, R), R;
        R -> R
    end.

%% A heap copy of a term, so a map key does not share words with a literal.
%% The compiler cannot see through it, so the result is always a run-time term.
%% (A term built from literals alone, such as {v, {list_to_integer("3"), a}},
%% is folded into a module literal and a call using it names the literal.)
fresh(T) -> binary_to_term(term_to_binary(T)).

%% Every probe key as a run-time term.
qs() -> [fresh(K) || K <- keys() ++ extra()].
external_pid() ->
    binary_to_term(<<131, 88, 119, 6, "x@host", 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 1>>).
atom_key() -> list_to_atom("corpus_atom_" ++ integer_to_list(7)).

lit_hamt_key() -> maps:from_list([{{h, I}, I} || I <- lists:seq(1, 40)]).

lit_flat() ->
    #{1 => a, 1.0 => b, 0 => c, 0.0 => d, -0.0 => e, <<"abc">> => f, "str" => g,
      {1, 2.0} => h, {1.0, 2} => i, {{1, a}, [b]} => j, [a, b | c] => k,
      #{1 => x} => l, [] => m, {} => n}.

lit_hamt() ->
    maps:from_list([{{lit, I}, I} || I <- lists:seq(1, 40)]
                   ++ [{1, a}, {1.0, b}, {"str", c}, {{1, 2.0}, d}, {<<"abc">>, e}]).

main() ->
    equality_matrix(),
    literal_operand_equality(),
    sizes_and_builders(),
    literal_maps(),
    bound_keys(),
    gc_interleaved(),
    literal_keys_in_hamt(),
    maps_built_differently(),
    overlay_removes(),
    dynamic_queries(),
    ok.

%% ------------------------------------------------------- dynamic dispatch

%% erlc turns a direct `maps:is_key/2` into the `is_map_key` guard BIF, so
%% only a dynamic call reaches the `maps:is_key/2` BIF itself: `apply/3`, a
%% `fun maps:is_key/2` and a variable `Mod:Fun` call, on a flat and a HAMT map
%% and on a non-map, whose `{badmap, M}` names `maps:is_key/2` and its error
%% info.
dynamic_queries() ->
    Mod = id(maps),
    Fun = id(is_key),
    Ext = fun maps:is_key/2,
    Hamt = maps:from_list([{N, N} || N <- lists:seq(1, 40)]),
    Rows = [{K, M} || M <- [#{a => 1}, Hamt, not_a_map, [a]], K <- [a, 7, 99]],
    lists:foreach(
      fun({K, M}) ->
              io:format("DYN ~0p ~0p~n",
                        [K, [dyn(fun() -> apply(maps, is_key, [K, M]) end),
                             dyn(fun() -> Ext(K, M) end),
                             dyn(fun() -> Mod:Fun(K, M) end)]])
      end, Rows).

dyn(F) ->
    try F()
    catch C:R:St -> {C, R, [{M, Fn, A, [I || {error_info, _} = I <- L]}
                            || {M, Fn, A, L} <- lists:sublist(St, 1)]}
    end.

id(X) -> X.

%% ---------------------------------------------------------------- equality

equality_matrix() ->
    Ks = [fresh(K) || K <- keys()],
    Fresh = qs(),
    lists:foreach(
      fun({I, K}) ->
              Row = [eqrow(K, Q) || Q <- Fresh],
              io:format("EQ ~w ~s~n", [I, Row])
      end, lists:zip(lists:seq(1, length(Ks)), Ks)),
    %% the same pairs inside a tuple, so the comparison is a nested visit
    lists:foreach(
      fun({I, K}) ->
              Row = [eqrow({a, [K]}, {a, [Q]}) || Q <- Fresh],
              io:format("EQN ~w ~s~n", [I, Row])
      end, lists:zip(lists:seq(1, length(Ks)), Ks)).

eqrow(A, B) ->
    [case A =:= B of true -> $1; false -> $0 end,
     case A =/= B of true -> $1; false -> $0 end,
     case A == B of true -> $1; false -> $0 end,
     $\s].

%% A run-time term against an operand written literally in the comparison, so
%% the compiler keeps the literal as an operand and one side is a module literal.

literal_operand_equality() ->
    lists:foreach(
      fun({I, Q}) ->
              io:format("EL ~w ~w~n", [I,
                  [Q =:= {1, 2.0}, Q =:= [a, b | c], Q =:= #{1 => x}, Q =:= {{1, a}, [b]},
                   Q == {1, 2.0}, Q =/= <<"abc">>, Q =:= 1.0, Q =:= -0.0, Q =:= +0.0,
                   Q =:= (1 bsl 70), Q =:= -(1 bsl 70), Q =:= "str", Q =:= [],
                   Q =:= {x, {1, 2.0, "s"}}, Q =/= {1.0, 2}, {Q} =:= {{1, 2.0}},
                   [Q] =:= [<<1:3>>], Q =:= {<<"abc">>, <<1:3>>}]])
      end, lists:zip(lists:seq(1, length(qs())), qs())).

%% -------------------------------------------------------- sizes x builders

sizes_and_builders() ->
    lists:foreach(
      fun(Builder) ->
              lists:foreach(fun(Size) -> run_map(Builder, Size) end,
                            [0, 1, 32, 33, 64, 1000])
      end, [from_list, puts, updates, removes, message, ets, pterm]).

pairs(Size) ->
    Ks = [fresh(K) || K <- lists:sublist(keys(), Size)],
    Known = [{K, I} || {I, K} <- lists:zip(lists:seq(1, length(Ks)), Ks)],
    Pad = [{{pad, N}, 0} || N <- lists:seq(1, max(0, Size - length(Ks)))],
    Known ++ Pad.

build(from_list, Pairs) -> maps:from_list(Pairs);
build(puts, Pairs) -> lists:foldl(fun({K, V}, M) -> M#{K => V} end, #{}, Pairs);
build(updates, Pairs) ->
    Zero = lists:foldl(fun({K, _}, M) -> M#{K => 0} end, #{}, Pairs),
    lists:foldl(fun({K, V}, M) -> M#{K := V} end, Zero, Pairs);
build(removes, Pairs) ->
    Junk = [{{junk, N}, N} || N <- lists:seq(1, 20)],
    M = lists:foldl(fun({K, V}, A) -> A#{K => V} end, #{}, Pairs ++ Junk),
    lists:foldl(fun({K, _}, A) -> maps:remove(K, A) end, M, Junk);
build(message, Pairs) ->
    self() ! {corpus_map, build(puts, Pairs)},
    receive {corpus_map, M} -> M end;
build(ets, Pairs) ->
    T = ets:new(corpus, [set]),
    ets:insert(T, {k, build(puts, Pairs)}),
    [{k, M}] = ets:lookup(T, k),
    ets:delete(T),
    M;
build(pterm, Pairs) ->
    persistent_term:put(corpus_pterm, build(puts, Pairs)),
    M = persistent_term:get(corpus_pterm),
    persistent_term:erase(corpus_pterm),
    M.

run_map(Builder, Size) ->
    M = build(Builder, pairs(Size)),
    Qs = qs(),
    io:format("MAP ~w ~w size=~w~n", [Builder, Size, map_size(M)]),
    lists:foreach(
      fun({I, Q}) ->
              io:format("Q ~w ~w ~w ~s~n", [Builder, Size, I, answers(Q, M)])
      end, lists:zip(lists:seq(1, length(Qs)), Qs)),
    sets_queries(Builder, Size, M).

answers(Q, M) ->
    io_lib:format("~w ~w ~w ~w ~w ~w ~w",
                  [maps:is_key(Q, M), erlang:is_map_key(Q, M), get1(Q, M),
                   maps:get(Q, M, dflt), maps:find(Q, M),
                   case M of #{Q := V} -> V; _ -> nomatch end,
                   get_erl(Q, M)]).

get1(Q, M) -> try maps:get(Q, M) catch error:{badkey, _} -> badkey end.
get_erl(Q, M) -> try erlang:map_get(Q, M) catch error:{badkey, _} -> badkey end.

sets_queries(Builder, Size, M) ->
    Elements = maps:keys(M),
    Qs = qs(),
    FromList = sets:from_list(Elements, [{version, 2}]),
    Folded = lists:foldl(fun sets:add_element/2, sets:new([{version, 2}]), Elements),
    lists:foreach(
      fun({I, Q}) ->
              io:format("S ~w ~w ~w ~w ~w~n",
                        [Builder, Size, I, sets:is_element(Q, FromList),
                         sets:is_element(Q, Folded)])
      end, lists:zip(lists:seq(1, length(Qs)), Qs)).

%% ---------------------------------------------------------- module literals

literal_maps() ->
    lists:foreach(
      fun({Name, M}) ->
              Qs = qs(),
              lists:foreach(
                fun({I, Q}) ->
                        io:format("L ~w ~w ~s~n", [Name, I, answers(Q, M)])
                end, lists:zip(lists:seq(1, length(Qs)), Qs))
      end, [{flat, lit_flat()}, {hamt, lit_hamt()}]),
    %% literal keys against resident maps
    M = maps:from_list([{{1, 2.0}, a}, {{1.0, 2}, b}, {"str", c}, {<<"abc">>, d}]),
    io:format("LK ~w ~w ~w ~w ~w~n",
              [maps:is_key({1, 2.0}, M), maps:is_key({1.0, 2}, M),
               maps:is_key({1, 2}, M), maps:is_key("str", M), maps:is_key(<<"abc">>, M)]).

%% ---------------------------------------------------- keys over the bound

bound_keys() ->
    lists:foreach(
      fun(Size) ->
              Wide = lists:seq(1, 10000),
              WideOther = lists:seq(1, 9999) ++ [0],
              Deep = dag(14),
              DeepOther = dag_other(14),
              Pairs = [{Wide, wide}, {Deep, deep}] ++ [{{pad, N}, N} || N <- lists:seq(1, Size)],
              M = lists:foldl(fun({K, V}, A) -> A#{K => V} end, #{}, Pairs),
              io:format("B ~w ~w ~w ~w ~w ~w ~w ~w~n",
                        [Size,
                         maps:is_key(lists:seq(1, 10000), M),
                         maps:is_key(WideOther, M),
                         maps:get(dag(14), M, none),
                         maps:is_key(DeepOther, M),
                         dag(14) =:= dag(14), dag(14) =:= DeepOther,
                         lists:seq(1, 10000) =:= WideOther])
      end, [0, 5, 64, 300]).

dag(0) -> a;
dag(N) -> X = dag(N - 1), {X, X}.

dag_other(N) -> dag_other(N, N).
dag_other(0, _) -> b;
dag_other(N, L) -> X = dag_other(N - 1, L), Y = dag(N - 1), {X, Y}.

%% ------------------------------------------- lookups with forced collections

gc_interleaved() ->
    lists:foreach(
      fun({Builder, Size}) ->
              Parent = self(),
              {Pid, Ref} =
                  spawn_opt(fun() ->
                                    M = build(Builder, pairs(Size)),
                                    Qs = qs(),
                                    Results =
                                        [begin
                                             _Junk = lists:seq(1, 300 + I),
                                             case I rem 5 of
                                                 0 -> erlang:garbage_collect();
                                                 _ -> ok
                                             end,
                                             {maps:is_key(Q, M), maps:get(Q, M, dflt),
                                              maps:find(Q, M), Q =:= Q}
                                         end || {I, Q} <- lists:zip(lists:seq(1, length(Qs)), Qs)],
                                    Parent ! {gc_done, erlang:phash2(Results)}
                            end,
                            [monitor, {min_heap_size, 233}, {fullsweep_after, 0}]),
              receive
                  {gc_done, H} ->
                      io:format("GC ~w ~w ~w~n", [Builder, Size, H])
              end,
              receive {'DOWN', Ref, process, Pid, _} -> ok end
      end, [{puts, 33}, {puts, 64}, {from_list, 64}, {updates, 33}]).

%% ------------------------------- literal keys against runtime-built HAMTs
%%
%% Each key below is written literally in the call, so the compiler makes it a
%% module literal and the query hashes it from the literal forest. H holds
%% more than 32 keys, so it is a HAMT, and contains every present key.

lit_hamt_present() ->
    Sub = binary:part(<<"xxabcxx">>, 2, 3),
    [{{lit, 7}, 1}, {{1 bsl 70, <<"abc">>}, 2}, {{1, 2.0}, 3}, {2.5, 4},
     {-0.0, 5}, {-(1 bsl 70), 6}, {{a, {b, {c, [d | e]}}}, 7}, {Sub, 8},
     {{lit, <<"s">>, [1, 2.0]}, 9}].

lit_hamts() ->
    Fill = [{{fill, I}, I} || I <- lists:seq(1, 40)],
    Present = lit_hamt_present(),
    FromList = maps:from_list(Fill ++ Present),
    Puts = lists:foldl(fun({K, V}, M) -> M#{K => V} end, #{}, Fill ++ Present),
    Grown = lists:foldl(fun({K, V}, M) -> M#{K => V} end, FromList,
                        [{{extra, I}, I} || I <- lists:seq(1, 20)]),
    Shrunk = lists:foldl(fun(I, M) -> maps:remove({extra, I}, M) end, Grown,
                         lists:seq(1, 20)),
    [{from_list, FromList}, {puts, Puts}, {grown_then_shrunk, Shrunk}].

literal_keys_in_hamt() ->
    lists:foreach(
      fun({Name, H}) ->
              io:format("LH ~w size=~w present=~w~n",
                        [Name, map_size(H), lit_present(H)]),
              io:format("LH ~w absent=~w~n", [Name, lit_absent(H)])
      end, lit_hamts()).

lit_present(H) ->
    Sub = binary:part(<<"xxabcxx">>, 2, 3),
    [maps:is_key({lit, 7}, H),
     maps:get({1 bsl 70, <<"abc">>}, H, d),
     case H of #{{1, 2.0} := V1} -> V1; _ -> none end,
     maps:get(2.5, H),
     maps:is_key(-0.0, H),
     maps:get(-(1 bsl 70), H, d),
     erlang:map_get({a, {b, {c, [d | e]}}}, H),
     maps:get(Sub, H, d),
     maps:is_key({lit, <<"s">>, [1, 2.0]}, H),
     case H of #{{lit, 7} := A, {1, 2.0} := B} -> {A, B}; _ -> none end,
     case H of #{{lit, 7} := _, {lit, 8} := _} -> both; _ -> missing end].

lit_absent(H) ->
    [maps:is_key({lit, 8}, H),
     maps:get({1 bsl 71, <<"abc">>}, H, d),
     maps:is_key({1, 2}, H),
     maps:is_key(2.5000001, H),
     maps:is_key(0.0, H),
     maps:is_key(2, H),
     maps:is_key(-(1 bsl 71), H),
     maps:is_key({a, {b, {c, [d | f]}}}, H),
     maps:is_key({a, {b, {c, [d]}}}, H),
     case H of #{{lit, 9} := _} -> yes; _ -> no end,
     try maps:get({lit, 10}, H) catch error:{badkey, K} -> {badkey, K} end].

%% ------------------------------------------- maps built different ways

lit34() ->
    #{k1 => 1, k2 => 2, k3 => 3, k4 => 4, k5 => 5, k6 => 6, k7 => 7, k8 => 8, k9 => 9, k10 => 10, k11 => 11, k12 => 12, k13 => 13, k14 => 14, k15 => 15, k16 => 16, k17 => 17, k18 => 18, k19 => 19, k20 => 20, k21 => 21, k22 => 22, k23 => 23, k24 => 24, k25 => 25, k26 => 26, k27 => 27, k28 => 28, k29 => 29, k30 => 30, k31 => 31, k32 => 32, k33 => 33, k34 => 34}.

maps_built_differently() ->
    Atoms = [list_to_atom("k" ++ integer_to_list(I)) || I <- lists:seq(1, 34)],
    Runtime = maps:from_list(lists:zip(Atoms, lists:seq(1, 34))),
    ByPuts = lists:foldl(fun({K, V}, M) -> M#{K => V} end, #{},
                         lists:zip(lists:reverse(Atoms), lists:reverse(lists:seq(1, 34)))),
    eqline(runtime_atoms_vs_literal34, Runtime, lit34()),
    eqline(puts_vs_literal34, ByPuts, lit34()),
    eqline(puts_vs_from_list, ByPuts, Runtime),
    Small = maps:from_list(lists:zip(lists:sublist(Atoms, 3), [1, 2, 3])),
    eqline(runtime_small_vs_literal, Small, #{k1 => 1, k2 => 2, k3 => 3}),
    Big = maps:from_list([{{big, I}, I} || I <- lists:seq(1, 45)]),
    Grown = lists:foldl(fun(I, M) -> M#{{big, I} => I} end, #{}, lists:seq(1, 45)),
    eqline(from_list_vs_puts_45, Big, Grown),
    Keep = lists:seq(1, 10),
    Shrunk = lists:foldl(fun(I, M) -> maps:remove({big, I}, M) end, Grown,
                         lists:seq(11, 45)),
    Flat = maps:from_list([{{big, I}, I} || I <- Keep]),
    eqline(shrunk_vs_flat, Shrunk, Flat),
    eqline(shrunk_vs_flat_nested, {x, [Shrunk]}, {x, [Flat]}),
    eqline(shrunk_vs_other_values, Shrunk,
           maps:from_list([{{big, I}, I + 1} || I <- Keep])),
    eqline(shrunk_vs_one_less, Shrunk, maps:remove({big, 1}, Flat)),
    io:format("MB sizes ~w~n", [[map_size(M) || M <- [Runtime, ByPuts, Big, Shrunk, Flat]]]),
    io:format("MB keys ~w~n", [maps:keys(Shrunk) =:= maps:keys(Flat)]).

eqline(Name, A, B) ->
    io:format("MB ~w ~s~s~n", [Name, eqrow(A, B), eqrow(B, A)]).

%% ------------------------------------- removes through the overlay

overlay_removes() ->
    Base = [{{base, I}, I} || I <- lists:seq(1, 40)],
    H0 = maps:from_list(Base),
    %% keys that enter through the overlay of a Store-backed map
    H1 = lists:foldl(fun(I, M) -> M#{{ov, I} => I} end, H0, lists:seq(1, 10)),
    %% remove some overlay keys and some base keys
    H2 = lists:foldl(fun(K, M) -> maps:remove(K, M) end, H1,
                     [{ov, 2}, {ov, 5}, {ov, 10}, {base, 3}, {base, 40}]),
    %% re-add a removed overlay key and a removed base key with new values
    H3 = H2#{{ov, 5} => again, {base, 3} => back},
    lists:foreach(
      fun({Name, H}) ->
              Q = [maps:is_key(K, H) || K <- probe_keys()],
              G = [maps:get(K, H, none) || K <- probe_keys()],
              io:format("OV ~w size=~w ~w ~w~n", [Name, map_size(H), Q, G]),
              io:format("OV ~w literal=~w~n", [Name,
                  [maps:is_key({ov, 2}, H), maps:is_key({ov, 3}, H),
                   maps:get({ov, 5}, H, none), maps:is_key({base, 3}, H),
                   maps:get({base, 3}, H, none), maps:is_key({base, 40}, H),
                   case H of #{{ov, 10} := _} -> yes; _ -> no end]])
      end, [{h1, H1}, {h2, H2}, {h3, H3}]),
    eqline(h2_vs_rebuilt, H2, maps:from_list(maps:to_list(H2))),
    eqline(h3_vs_h2, H3, H2).

probe_keys() ->
    [{ov, I} || I <- lists:seq(1, 11)] ++ [{base, I} || I <- [1, 2, 3, 4, 39, 40, 41]].

%% ---------------------------------------- slot-exit and reduction loops

%% One line per query shape: the extra scheduler slot openings and the extra
%% reductions of 1000 iterations over an empty loop of the same shape.
loops() ->
    lists:foreach(
      fun({Name, Cs, Red}) ->
              io:format("LOOP ~w context_switches=~w reductions=~w~n", [Name, Cs, Red])
      end, query_loops(1000)).

%% query_loops(Iterations) -> [{Name, ContextSwitches, Reductions}] with the
%% control loop's cost already subtracted.
query_loops(N) ->
    Ks = pairs(64),
    Flat = maps:from_list(lists:sublist(Ks, 8)),
    Hamt = maps:from_list(Ks),
    Puts = lists:foldl(fun({K, V}, M) -> M#{K => V} end, #{}, Ks),
    Key = {v, {3, a}},
    %% The compiler folds both Key and the list_to_integer/1 form of it into a
    %% module literal, so RKey is a literal too. FKey is a heap copy made at
    %% run time, so queries with it read a resident register.
    RKey = {v, {list_to_integer("3"), a}},
    FKey = binary_to_term(term_to_binary(Key)),
    Flat2 = Flat#{Key => 1},
    Hamt2 = Hamt#{Key => 1},
    Puts2 = Puts#{Key => 1},
    SFrom = sets:from_list([K || {K, _} <- Ks] ++ [Key], [{version, 2}]),
    SAdd = lists:foldl(fun sets:add_element/2, sets:new([{version, 2}]),
                       [K || {K, _} <- Ks] ++ [Key]),
    Mk = fun(X, Y) -> {v, {X, Y, [X, Y]}} end,
    EqA = Mk(3, a),
    EqB = Mk(3, a),
    EqC = Mk(3, b),
    DeepA = {Mk(1, 2), {Mk(2, 3), Mk(4, 5)}},
    DeepB = {Mk(1, 2), {Mk(2, 3), Mk(4, 5)}},
    Cases =
        [{is_key_flat, fun() -> maps:is_key(Key, Flat2) end},
         {is_key_hamt, fun() -> maps:is_key(Key, Hamt2) end},
         {is_key_puts, fun() -> maps:is_key(Key, Puts2) end},
         {is_map_key_puts, fun() -> erlang:is_map_key(Key, Puts2) end},
         {get_hamt, fun() -> maps:get(Key, Hamt2) end},
         {get_puts, fun() -> maps:get(Key, Puts2) end},
         {match_puts, fun() -> case Puts2 of #{Key := _} -> ok end end},
         {absent_puts, fun() -> maps:is_key({v, {4, a}}, Puts2) end},
         {is_key_folded, fun() -> maps:is_key(RKey, Hamt2) end},
         {get_folded, fun() -> maps:get(RKey, Puts2) end},
         {match_folded, fun() -> case Puts2 of #{RKey := _} -> ok end end},
         {is_key_resident, fun() -> maps:is_key(FKey, Hamt2) end},
         {get_resident, fun() -> maps:get(FKey, Puts2) end},
         {match_resident, fun() -> case Puts2 of #{FKey := _} -> ok end end},
         %% These call a function with the compound key as an argument. The
         %% control makes the same call to a function that does nothing, so
         %% the argument-passing cost is not charged to the query.
         {sets_from_list, fun() -> sets:is_element(RKey, SFrom) end,
          fun() -> noop2(RKey, SFrom) end},
         {sets_add_element, fun() -> sets:is_element(RKey, SAdd) end,
          fun() -> noop2(RKey, SAdd) end},
         {eq_compound, fun() -> EqA =:= EqB end},
         {ne_compound, fun() -> EqA =/= EqC end},
         {eq_deep, fun() -> DeepA =:= DeepB end}],
    [begin
         {Name, F, ControlF} = case Case of
                                   {Name0, F0} -> {Name0, F0, fun() -> ok end};
                                   {_, _, _} -> Case
                               end,
         {ControlCs, ControlRed} = measure(fun() -> loop(N, ControlF) end),
         {Cs, Red} = measure(fun() -> loop(N, F) end),
         {Name, Cs - ControlCs, Red - ControlRed}
     end || Case <- Cases].

noop2(_, _) -> ok.

loop(0, _) -> ok;
loop(N, F) -> F(), loop(N - 1, F).

measure(F) ->
    erlang:garbage_collect(),
    {Cs0, _} = erlang:statistics(context_switches),
    {reductions, R0} = process_info(self(), reductions),
    F(),
    {reductions, R1} = process_info(self(), reductions),
    {Cs1, _} = erlang:statistics(context_switches),
    {Cs1 - Cs0, R1 - R0}.

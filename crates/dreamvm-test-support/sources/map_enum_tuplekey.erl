%% map_enum_tuplekey.erl -- regression guard for map enumeration over a map
%% whose KEYS are themselves 2-tuples (the Phoenix.Tracker.State.replicas
%% shape: #{ {Node, Vsn} => up | down }).
%%
%% Why this fixture exists
%% -----------------------
%% A Phoenix-LiveView presence load rig reported a FunctionClauseError in
%% Phoenix.Tracker.State.down_replicas/1 with the bare KEY tuple
%% {nonode@nohost, Vsn} as the argument, hypothesised to be a DREAM
%% map-comprehension / map-enumeration bug yielding the KEY instead of a
%% {Key, Value} pair. 2-tuple keys make any "bare key vs {K,V} pair"
%% confusion observable, because a bare key {Node, Vsn} *also* passes
%% is_tuple + arity-2 tests, so a careless enumerator that emitted keys
%% would be silently mis-read as a pair.
%%
%% The committed artifact pins five curated ERLANG enumeration paths over
%% such a map (maps:fold/3, the maps:next/1 iterator walk, maps:to_list/1,
%% and the `K := V <- Map` generator in its pair and value-filtered forms)
%% as the interp-oracle rows regenerated against the mise-pinned OTP. These
%% are the paths the Elixir/Erlang comprehension lowerings emit over such a
%% map; the Elixir citation below is the dated beam_disasm observation that
%% motivated them, not a path this module itself exercises:
%%
%%   - maps:fold/3  -- the path `Enum.reduce/3` over a map (and therefore
%%     Elixir `for {K,V} <- Map`) compiles to. OTP `Elixir.Enum.reduce/3`
%%     calls `maps:fold(Fun, Acc, Map)` with `Fun(K, V, Acc)`; the reducer
%%     receives the KEY and VALUE as separate arguments. (Verified via
%%     beam_disasm of Elixir.Enum.beam: label 623 -> call_ext maps:fold/3.)
%%   - maps:next/1 iterator walk -- the protocol maps:fold/3 itself uses
%%     (maps.beam fold/3 -> iterator/1 -> next/1 -> fold_1/4).
%%   - maps:to_list/1 -- the alternative enumerable form.
%%   - the `K := V <- Map` map generator (erts_internal:mc_iterator path).
%%
%% Every path must yield {Key, Value} association data, NEVER a bare key.
%% down_filter/0's motivating Elixir call is
%%   `for {Replica, down} <- Replicas, do: Replica`
%% (Phoenix.Tracker.State.down_replicas/1); the committed witness is the
%% equivalent Erlang value-filtered generator returning the down KEYS.
%%
%% OTP source citations:
%%   - maps:fold/3, iterator/1, next/1: lib/stdlib/src/maps.erl. fold/3
%%     delegates to iterator/1 + next/1 + fold_1/4, calling Fun(K,V,Acc).
%%   - erts_internal:map_next/3: erts/emulator/beam/erl_map.c
%%     (erts_internal_map_next_3) -- iterator chain {K,V,NextIter}.
%%   - maps:to_list/1: lib/stdlib/src/maps.erl line ~525 -> map_next list mode.

-module(map_enum_tuplekey).
-export([fold_pairs/0, iterator_pairs/0, to_list_pairs/0, comprehension_pairs/0,
         down_filter/0]).

%% #{ {a,1} => up, {b,2} => down, {c,3} => up }
themap() ->
    #{ {a, 1} => up, {b, 2} => down, {c, 3} => up }.

%% maps:fold/3 -- the EXACT path Elixir `for {K,V} <- Map` lowers to.
%% Fun receives K and V separately; we re-pair them and sort for a stable
%% comparison. A regression that fed the key into the value position would
%% produce {{a,1}, {a,1}}-shaped junk.
fold_pairs() ->
    L = maps:fold(fun(K, V, Acc) -> [{K, V} | Acc] end, [], themap()),
    lists:sort(L).

%% maps:next/1 iterator walk -- the protocol fold/3 uses internally.
iterator_pairs() ->
    L = walk(maps:next(maps:iterator(themap())), []),
    lists:sort(L).

walk(none, Acc) -> Acc;
walk({K, V, Next}, Acc) -> walk(maps:next(Next), [{K, V} | Acc]).

%% maps:to_list/1 -- the alternative enumerable form.
to_list_pairs() ->
    lists:sort(maps:to_list(themap())).

%% `K := V <- Map` map generator (erts_internal:mc_iterator path).
comprehension_pairs() ->
    lists:sort([ {K, V} || K := V <- themap() ]).

%% The Erlang witness for the motivating Elixir filter (see the preamble):
%% returns the KEYS whose value is `down`, here just [{b,2}].
down_filter() ->
    lists:sort([ K || K := down <- themap() ]).

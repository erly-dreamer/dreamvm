%% Term order, `=:=` and map keys for funs, maps and references
%% (dream_term_identity_diff).
%%
%% `parity/0` rows must print the same on DREAM and pinned OTP. `divergence/0`
%% rows cover inputs where pinned OTP's term order disagrees with its own
%% `=:=`: funs decoded with another 16-byte `uniq` or arity than their loaded
%% code (equal in term order and under `==`, yet not `=:=`), maps and ETS
%% tables keyed by such funs, and remote references decoded with padded ids.
%% Decoded funs that differ only in `old_uniq` are one fun on OTP and two on
%% DREAM. DREAM keeps term order consistent with `=:=` there; the differential
%% test pins each VM's answer.
-module(term_identity_probe).
-export([run/0]).

-compile({no_inline, [id/1]}).

id(X) -> X.

local() -> fun() -> ok end.
local(X) -> fun() -> X end.

run() ->
    parity(),
    divergence(),
    ok.

parity() ->
    F = local(),
    RoundTrip = binary_to_term(term_to_binary(F)),
    [W1, W2, W3] = [reuniq(F, U) || U <- [1, 2, 3]],
    WA = rearity(F, 1),
    G = local(a),
    GW = reuniq(G, 9),
    Ints = [{I, I} || I <- lists:seq(1, 40)],
    row(p_local_round_trip, {F =:= RoundTrip, F == RoundTrip, order(F, RoundTrip)}),
    row(p_decoded_funs_of_other_code,
        {F =:= W1, W1 =:= W2, F =:= WA, G =:= GW}),
    row(p_local_before_external, order(F, fun lists:map/2)),
    row(p_funs_by_free_variables, order(local(a), local(b))),
    row(p_distinct_funs_small_map, map_size(#{W1 => 1, W2 => 2, W3 => 3})),
    row(p_distinct_funs_put_small, map_size((id(#{W1 => 1}))#{W2 => 2})),

    Large = maps:from_list(Ints),
    Rev = lists:foldl(fun({K, V}, M) -> M#{K => V} end, #{}, lists:reverse(Ints)),
    row(p_large_maps_by_contents, {Large =:= Rev, order(Large, Rev)}),
    row(p_large_map_as_key, maps:find(Rev, #{Large => hit})),
    row(p_large_map_update_key, map_size((id(#{Large => hit}))#{Rev := changed})),
    row(p_int_and_float_keys,
        {#{1 => a} == #{1.0 => a}, #{1 => a} =:= #{1.0 => a}, order(#{1 => a}, #{1.0 => a})}),
    row(p_int_and_float_values,
        {#{a => 1} == #{a => 1.0}, #{a => 1} =:= #{a => 1.0}, order(#{a => 1}, #{a => 1.0})}),
    row(p_map_order_by_size_then_keys, {order(#{a => 2}, #{b => 1}), order(#{a => 1, b => 2}, #{c => 0})}),
    row(p_mixed_key_order, order(#{1 => a, a => 1}, #{1.0 => a, a => 1})),

    [RA, RB, RC] = [ref(Ids) || Ids <- [[17], [17, 0, 0, 0, 0], [18]]],
    row(p_padded_refs, {RA =:= RB, RA == RB, order(RA, RB), order(RA, RC)}),
    row(p_padded_refs_small_map, map_size(#{RA => 1, RB => 2})),
    row(p_padded_refs_put_large, map_size(maps:merge(Large, #{RA => 1, RB => 2}))),
    ok.

divergence() ->
    F = local(),
    [W1, W2, W3] = [reuniq(F, U) || U <- [1, 2, 3]],
    Ints = [{I, I} || I <- lists:seq(1, 40)],
    %% Not `=:=`, so not `==` and never tied in term order.
    row(d_decoded_funs_equal_arith, {F == W1, W1 == W2}),
    row(d_decoded_funs_order, {order(W1, W2), order(W2, W1), F < W1 orelse F > W1}),
    row(d_decoded_funs_usort, length(lists:usort([W2, F, W1]))),
    %% The same pairs in either insertion order make one map.
    X = maps:from_list([{W1, 1}, {W2, 2}]),
    Y = maps:from_list([{W2, 2}, {W1, 1}]),
    row(d_fun_keyed_maps, {X =:= Y, order(X, Y)}),
    %% Distinct funs stay distinct keys of a large map.
    Put = ((maps:from_list(Ints))#{W1 => 1})#{W2 => 2},
    row(d_distinct_funs_put_large,
        {map_size(Put#{W3 => 3}), [maps:get(W, Put#{W3 => 3}, missing) || W <- [W1, W2, W3]]}),
    %% `=:=` references are one key of a large map built at once.
    [RA, RB] = [ref(Ids) || Ids <- [[17], [17, 0, 0, 0, 0]]],
    row(d_padded_refs_from_list_large,
        map_size(maps:from_list(Ints ++ [{RA, 1}, {RB, 2}]))),
    %% Decoded funs that differ only in `old_uniq`, which ordinary compilers
    %% derive from the module MD5, are distinct funs.
    [O1, O2] = [wire_fun(100), wire_fun(200)],
    row(d_old_uniq_variants, {O1 =:= O2, O1 == O2, order(O1, O2), map_size(#{O1 => 1, O2 => 2})}),
    %% ETS keys follow the same identity.
    Ordered = ets:new(ordered, [ordered_set]),
    true = ets:insert(Ordered, [{F, 1}, {W1, 2}]),
    row(d_ets_ordered_set_decoded_funs, ets:info(Ordered, size)),
    Bag = ets:new(bag, [bag]),
    true = ets:insert(Bag, [{RA, 1}, {RB, 2}]),
    row(d_ets_bag_padded_refs, length(ets:lookup(Bag, RA))),
    Set = ets:new(set, [set]),
    true = ets:insert(Set, {RA, 1}),
    row(d_ets_set_padded_refs, ets:lookup_element(Set, RB, 2, none)),
    ok.

%% `F` re-encoded with every byte of its 16-byte `uniq` set to `U`.
reuniq(F, U) ->
    <<131, 112, Size:32, Arity:8, _:16/binary, Rest/binary>> = term_to_binary(F),
    binary_to_term(<<131, 112, Size:32, Arity:8, (binary:copy(<<U>>, 16))/binary, Rest/binary>>).

%% A fun of the unloaded module `nomod` decoded with the given `old_uniq`.
wire_fun(OldUniq) ->
    Enc = fun(T) -> <<131, B/binary>> = term_to_binary(T), B end,
    Body = <<0:8, (binary:copy(<<7>>, 16))/binary, 0:32, 0:32, (Enc(nomod))/binary,
             (Enc(0))/binary, (Enc(OldUniq))/binary, (Enc(self()))/binary>>,
    binary_to_term(<<131, 112, (byte_size(Body) + 4):32, Body/binary>>).

%% `F` re-encoded with another arity.
rearity(F, A) ->
    <<131, 112, Size:32, _:8, Rest/binary>> = term_to_binary(F),
    binary_to_term(<<131, 112, Size:32, A:8, Rest/binary>>).

%% A reference of node `a@b` with the given ids, in the layout of that length.
ref(Ids) ->
    IdBin = << <<I:32>> || I <- Ids >>,
    <<131, Node/binary>> = term_to_binary('a@b'),
    binary_to_term(<<131, 90, (length(Ids)):16, Node/binary, 1:32, IdBin/binary>>).

order(X, Y) when X < Y -> lt;
order(X, Y) when X > Y -> gt;
order(_, _) -> eq.

row(Tag, Value) ->
    io:format("~s|~p~n", [Tag, Value]).

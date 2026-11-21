-module(dream_oracle_fmt).
-export([fmt/1]).
fmt(T) -> lists:flatten(f(T)).
f(B) when is_bitstring(B) ->
  Sz = bit_size(B), Full = Sz div 8,
  <<Bytes:Full/binary, Rest/bitstring>> = B,
  Head = [integer_to_list(X) || <<X:8>> <= Bytes],
  Tail = case bit_size(Rest) of
           0 -> [];
           RB -> <<RV:RB>> = Rest, [io_lib:format("~w:~w", [RV, RB])]
         end,
  ["<<", lists:join(",", Head ++ Tail), ">>"];
f(T) when is_tuple(T) ->
  ["{", lists:join(",", [f(E) || E <- tuple_to_list(T)]), "}"];
f(M) when is_map(M) ->
  Pairs = maps:to_list(M),
  ["#{", lists:join(",", [[f(K), "=>", f(V)] || {K,V} <- Pairs]), "}"];
f(L) when is_list(L) -> fmt_list(L, []);
f(T) -> io_lib:format("~p", [T]).
fmt_list([], Acc) -> ["[", lists:join(",", lists:reverse(Acc)), "]"];
fmt_list([H|T], Acc) when is_list(T); T =:= [] -> fmt_list(T, [f(H)|Acc]);
fmt_list([H|T], Acc) ->
  ["[", lists:join(",", lists:reverse([f(H)|Acc])), "|", f(T), "]"].

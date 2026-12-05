%%% Hand-rolled fixture for the erly-syntax edoc tests.
%%% Exercises a broad sample of the EDoc tag vocabulary across ~40 comment sections.
%%% This triple-percent banner is an untagged block: the scanner reads it,
%%% collects no tag, and commits no section.
%%% DO NOT edit the module body for realism; it does not need to compile.

%% @doc A plausible utility module that covers list, dict, and math helpers.
%%
%% This multi-line @doc body continues here.
%% The scanner should join all continuation lines with newline separators.
%% @author Mizu <mizu@example.com>
%% @since 0.1
%% @version 1.0.0
%% @copyright 2024 erly contributors
-module(comprehensive_edoc).
-export([sum/1, product/1, mean/1, median/1, clamp/3,
         zip/2, unzip/1, flatten/1, group_by/2, partition/2,
         to_map/1, from_map/1, merge/2, diff/2, intersect/2,
         tally/1, frequencies/1, min_by/2, max_by/2,
         sliding_window/2, chunk/2, intersperse/2,
         take_while/2, drop_while/2, count_if/2,
         find/2, find_index/2, index_of/2,
         rotate/2, shuffle/1, sample/2,
         format_number/1, round_to/2, clamp_float/3,
         start/0, stop/0]).

%% @doc Compute the sum of a list of numbers.
%%
%% Returns 0 for the empty list.
%% @spec sum(List :: [number()]) -> number()
%% @param List The list of numbers to sum.
%% @returns The arithmetic sum, or 0 for an empty list.
%% @since 0.1
sum([]) -> 0;
sum([H | T]) -> H + sum(T).

%% @doc Compute the product of a list of numbers.
%% @spec product(List :: [number()]) -> number()
%% @param List The list of numbers to multiply.
%% @returns The product, or 1 for an empty list.
product([]) -> 1;
product([H | T]) -> H * product(T).

%% @doc Compute the arithmetic mean of a non-empty list.
%% @spec mean(List :: [number()]) -> float()
%% @param List A non-empty list of numbers.
%% @throws {error, empty_list} if the list is empty.
%% @since 0.1
mean([]) -> erlang:error({error, empty_list});
mean(List) -> sum(List) / length(List).

%% @doc Compute the median of a list.
%%
%% For lists with an even number of elements, returns the mean of the two
%% middle elements. For odd-length lists, returns the middle element.
%% @spec median(List :: [number()]) -> number()
%% @param List A non-empty list of numbers.
%% @returns The median value.
%% @throws {error, empty_list} if the list is empty.
median([]) -> erlang:error({error, empty_list});
median(List) ->
    Sorted = lists:sort(List),
    N = length(Sorted),
    case N rem 2 of
        0 -> (lists:nth(N div 2, Sorted) + lists:nth(N div 2 + 1, Sorted)) / 2;
        1 -> lists:nth(N div 2 + 1, Sorted)
    end.

%% @doc Clamp an integer value to the range [Lo, Hi].
%% @spec clamp(Value :: integer(), Lo :: integer(), Hi :: integer()) -> integer()
%% @param Value The value to clamp.
%% @param Lo The lower bound (inclusive).
%% @param Hi The upper bound (inclusive).
%% @returns Value if it is within [Lo, Hi]; Lo if below; Hi if above.
clamp(Value, Lo, _Hi) when Value < Lo -> Lo;
clamp(Value, _Lo, Hi) when Value > Hi -> Hi;
clamp(Value, _Lo, _Hi) -> Value.

%% @doc Zip two lists into a list of 2-tuples.
%% @equiv lists:zip(A, B)
%% @see lists
zip(A, B) -> lists:zip(A, B).

%% @doc Unzip a list of 2-tuples into a pair of lists.
%% @equiv lists:unzip(Pairs)
%% @deprecated Use lists:unzip/1 directly.
unzip(Pairs) -> lists:unzip(Pairs).

%% @doc Flatten a (possibly nested) list one level.
%% @spec flatten(List :: [term()]) -> [term()]
%% @returns The list with one level of nesting removed.
flatten(List) -> lists:append(List).

%% @doc Group list elements by a key function.
%%
%% Returns a map from key to list of elements that share that key.
%% Order within each group follows the original list order.
%% @spec group_by(Fun :: fun((term()) -> term()), List :: [term()]) -> map()
%% @param Fun A function from element to grouping key.
%% @param List The list of elements to group.
%% @returns A map of key -> [element].
%% @since 0.1
%% @todo Add an option to preserve insertion order of keys.
group_by(Fun, List) ->
    lists:foldl(fun(E, Acc) ->
        K = Fun(E),
        maps:update_with(K, fun(V) -> V ++ [E] end, [E], Acc)
    end, #{}, List).

%% @doc Partition a list into two lists based on a predicate.
%% @spec partition(Pred :: fun((term()) -> boolean()), List :: [term()]) -> {[term()], [term()]}
%% @param Pred The predicate function.
%% @param List The list to partition.
%% @returns {Matching, NotMatching} where each element of List appears in exactly one.
partition(Pred, List) -> lists:partition(Pred, List).

%% @doc Convert a list of {Key, Value} pairs to a map.
%% @spec to_map(List :: [{term(), term()}]) -> map()
%% @returns A map built from the pairs; last writer wins on duplicate keys.
to_map(List) -> maps:from_list(List).

%% @doc Convert a map to a list of {Key, Value} pairs.
%% @spec from_map(Map :: map()) -> [{term(), term()}]
from_map(Map) -> maps:to_list(Map).

%% @doc Merge two maps; values from the second override the first.
%% @spec merge(A :: map(), B :: map()) -> map()
merge(A, B) -> maps:merge(A, B).

%% @doc Return entries in A whose keys are absent from B.
%% @spec diff(A :: map(), B :: map()) -> map()
%% @private
diff(A, B) ->
    maps:filter(fun(K, _V) -> not maps:is_key(K, B) end, A).

%% @doc Return a map of entries whose keys appear in both A and B.
%% Values from A are kept.
%% @spec intersect(A :: map(), B :: map()) -> map()
%% @private
intersect(A, B) ->
    maps:filter(fun(K, _V) -> maps:is_key(K, B) end, A).

%% @doc Count occurrences of each distinct element in a list.
%% @equiv frequencies(List)
%% @deprecated Use frequencies/1; tally/1 will be removed in the next major release.
%% @todo Remove before 1.0.
tally(List) -> frequencies(List).

%% @doc Return a map of element -> occurrence count.
%% @spec frequencies(List :: [term()]) -> #{term() => pos_integer()}
%% @since 0.2
frequencies(List) ->
    lists:foldl(fun(E, Acc) ->
        maps:update_with(E, fun(N) -> N + 1 end, 1, Acc)
    end, #{}, List).

%% @doc Find the element minimising a key function.
%% @spec min_by(Fun :: fun((term()) -> term()), List :: [term()]) -> term()
%% @param Fun A function from element to a comparable key.
%% @param List A non-empty list.
%% @throws {error, empty_list} if the list is empty.
min_by(_Fun, []) -> erlang:error({error, empty_list});
min_by(Fun, [H | T]) ->
    lists:foldl(fun(E, Acc) ->
        case Fun(E) < Fun(Acc) of true -> E; false -> Acc end
    end, H, T).

%% @doc Find the element maximising a key function.
%% @spec max_by(Fun :: fun((term()) -> term()), List :: [term()]) -> term()
%% @param Fun A function from element to a comparable key.
%% @param List A non-empty list.
%% @throws {error, empty_list} if the list is empty.
max_by(_Fun, []) -> erlang:error({error, empty_list});
max_by(Fun, [H | T]) ->
    lists:foldl(fun(E, Acc) ->
        case Fun(E) > Fun(Acc) of true -> E; false -> Acc end
    end, H, T).

%% @doc Produce overlapping windows of size N from a list.
%%
%% Each window is a sublist of exactly N consecutive elements.
%% Returns fewer windows than elements when the list is shorter than N.
%% @spec sliding_window(N :: pos_integer(), List :: [term()]) -> [[term()]]
%% @param N Window size; must be at least 1.
%% @param List The source list.
%% @returns A list of windows, each of length N (last window may be absent if
%% the list length is less than N).
%% @hidden
sliding_window(N, List) when N > 0 ->
    case length(List) < N of
        true -> [];
        false -> [lists:sublist(List, N) | sliding_window(N, tl(List))]
    end.

%% @doc Split a list into chunks of at most N elements.
%% @spec chunk(N :: pos_integer(), List :: [term()]) -> [[term()]]
%% @param N Maximum chunk size; must be at least 1.
%% @param List The source list.
%% @returns A list of sublists, each of length at most N.
%% @since 0.2
chunk(_N, []) -> [];
chunk(N, List) ->
    {Head, Tail} = lists:split(min(N, length(List)), List),
    [Head | chunk(N, Tail)].

%% @doc Insert a separator element between every pair of list elements.
%% @spec intersperse(Sep :: term(), List :: [term()]) -> [term()]
%% @return The list with Sep inserted between each pair.
intersperse(_Sep, []) -> [];
intersperse(_Sep, [X]) -> [X];
intersperse(Sep, [H | T]) -> [H, Sep | intersperse(Sep, T)].

%% @doc Take elements from the front of a list while the predicate holds.
%% @spec take_while(Pred :: fun((term()) -> boolean()), List :: [term()]) -> [term()]
take_while(Pred, List) -> lists:takewhile(Pred, List).

%% @doc Drop elements from the front of a list while the predicate holds.
%% @spec drop_while(Pred :: fun((term()) -> boolean()), List :: [term()]) -> [term()]
drop_while(Pred, List) -> lists:dropwhile(Pred, List).

%% @doc Count list elements satisfying a predicate.
%% @spec count_if(Pred :: fun((term()) -> boolean()), List :: [term()]) -> non_neg_integer()
%% @returns The number of elements for which Pred returns true.
count_if(Pred, List) -> length(lists:filter(Pred, List)).

%% @doc Return the first element satisfying a predicate, or false.
%% @spec find(Pred :: fun((term()) -> boolean()), List :: [term()]) -> {ok, term()} | false
%% @param Pred The predicate function.
%% @param List The list to search.
%% @return {ok, Element} for the first match, or false if none.
find(Pred, List) ->
    case lists:dropwhile(fun(E) -> not Pred(E) end, List) of
        [] -> false;
        [H | _] -> {ok, H}
    end.

%% @doc Return the 1-based index of the first element satisfying a predicate.
%% @spec find_index(Pred :: fun((term()) -> boolean()), List :: [term()]) ->
%%         {ok, pos_integer()} | false
%% @param Pred The predicate function.
%% @param List The list to search.
%% @returns {ok, Index} (1-based) or false if no match.
%% @see find/2
find_index(Pred, List) -> find_index(Pred, List, 1).
find_index(_Pred, [], _I) -> false;
find_index(Pred, [H | T], I) ->
    case Pred(H) of true -> {ok, I}; false -> find_index(Pred, T, I + 1) end.

%% @doc Return the 1-based index of the first occurrence of an element.
%% @spec index_of(Elem :: term(), List :: [term()]) -> {ok, pos_integer()} | false
%% @return {ok, Index} (1-based) or false if not present.
%% @see find_index/2
index_of(Elem, List) -> find_index(fun(E) -> E =:= Elem end, List).

%% @doc Rotate a list left by N positions.
%%
%% Positive N rotates left; the first N elements move to the end.
%% Negative N is not defined and may produce unexpected results.
%% @spec rotate(N :: non_neg_integer(), List :: [term()]) -> [term()]
%% @param N Number of positions to rotate left; 0 is identity.
%% @param List The list to rotate.
%% @made_up This is an unknown tag and should surface as Unknown("made_up").
rotate(0, List) -> List;
rotate(N, List) when N > 0 ->
    Len = length(List),
    Shift = N rem Len,
    {Front, Back} = lists:split(Shift, List),
    Back ++ Front.

%% @doc Return a random permutation of the list.
%% @spec shuffle(List :: [term()]) -> [term()]
%% @todo Use a seeded RNG for reproducibility in tests.
shuffle(List) ->
    Indexed = lists:zip(List, [rand:uniform() || _ <- List]),
    [E || {E, _} <- lists:sort(fun({_, A}, {_, B}) -> A =< B end, Indexed)].

%% @doc Draw N elements from a list uniformly at random without replacement.
%% @spec sample(N :: non_neg_integer(), List :: [term()]) -> [term()]
%% @param N The sample size; must be =< length(List).
%% @param List The source list.
%% @returns A list of N elements chosen without replacement.
%% @throws {error, sample_too_large} if N > length(List).
%% @since 0.3
sample(N, List) when N > length(List) -> erlang:error({error, sample_too_large});
sample(N, List) -> lists:sublist(shuffle(List), N).

%% @doc Format a number as a compact decimal string.
%% @spec format_number(N :: number()) -> string()
%% @returns A string representation with no trailing zeros.
format_number(N) when is_integer(N) -> integer_to_list(N);
format_number(N) -> float_to_list(N, [{decimals, 6}, compact]).

%% @doc Round a float to D decimal places.
%% @spec round_to(D :: non_neg_integer(), N :: float()) -> float()
%% @param D The number of decimal places; 0 rounds to nearest integer.
%% @param N The value to round.
round_to(D, N) ->
    Factor = math:pow(10, D),
    round(N * Factor) / Factor.

%% @doc Clamp a float to the range [Lo, Hi].
%% @spec clamp_float(Value :: float(), Lo :: float(), Hi :: float()) -> float()
%% @see clamp/3
clamp_float(Value, Lo, _Hi) when Value < Lo -> Lo;
clamp_float(Value, _Lo, Hi) when Value > Hi -> Hi;
clamp_float(Value, _Lo, _Hi) -> Value.

%% @doc Start the module supervisor (placeholder).
%%
%% Starts any application-level resources this module requires.
%% In typical use this is called by the application callback.
%% @spec start() -> {ok, pid()} | {error, term()}
%% @returns {ok, Pid} on success, {error, Reason} on failure.
%% @private
%% @todo Implement supervisor linkage before shipping.
start() -> {ok, spawn(fun() -> ok end)}.

%% @doc Stop the module supervisor (placeholder).
%%
%% Tears down any application-level resources started by start/0.
%% Safe to call even if start/0 was never invoked.
%% @spec stop() -> ok
%% @private
%% @deprecated The lifecycle is now managed externally; call application:stop/1 instead.
stop() -> ok.

%% TODO: add a property test confirming round_to/2 is idempotent.

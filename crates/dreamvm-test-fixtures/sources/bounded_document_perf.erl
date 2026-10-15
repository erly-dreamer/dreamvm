%% The original graphs stay in this real BEAM actor across preparation/loops.
-module(bounded_document_perf).
-export([run/3]).

run(Case, Count, Observer) when Count > 0 ->
    {Left, Right} = source(Case),
    Prepared = bounded_document_perf_native:prepare(Case, Left, Right),
    Self = self(),
    Observer ! {document_ready, Self, Case, Prepared},
    receive
        {document_go, Self, ExpectedWitness} ->
            %% ExpectedWitness comes from the frozen ORIGINAL baseline only.
            true = (Prepared =:= ExpectedWitness),
            Expected = expected(Case, ExpectedWitness),
            Last = loop(Count, Case, Left, Right, ExpectedWitness, Expected, undefined),
            {document_done, Self, Case, Count, Last, Prepared}
    end.

source(scalar_equal) -> {17, 17};
source(constructed_tuple4_equal) -> {tuple(4), tuple(4)};
source(tuple0_equal) -> {tuple(0), tuple(0)};
source(tuple1_equal) -> {tuple(1), tuple(1)};
source(tuple1024_equal) -> {tuple(1024), tuple(1024)};
source(tuple1024_first) ->
    Left = tuple(1024), {Left, setelement(1, Left, 1)};
source(tuple1024_last) ->
    Left = tuple(1024), {Left, setelement(1024, Left, 1024)};
source(Case) when Case =:= map1024_iterate; Case =:= map1024_first;
                  Case =:= map1024_last_miss; Case =:= map1024_equal ->
    Pairs = [{I, value(I)} || I <- lists:seq(0, 1023)],
    {maps:from_list(Pairs), maps:from_list(lists:reverse(Pairs))}.

tuple(0) -> {};
tuple(Size) -> list_to_tuple(lists:seq(0, Size - 1)).
value(I) -> {value, I, [I, I + 1], <<I:32>>}.

expected(tuple1024_first, _Witness) -> {false, less, not_checked};
expected(tuple1024_last, _Witness) -> {false, less, not_checked};
expected(map1024_iterate, Witness) -> Witness;
expected(map1024_first, [{_Key, Value} | _]) -> Value;
expected(map1024_last_miss, Witness) ->
    {_Key, Value} = lists:last(Witness), {Value, missing};
expected(_EqualCase, _Witness) -> {true, equal, true}.

loop(0, _Case, _Left, _Right, _Witness, _Expected, Last) -> Last;
loop(N, Case, Left, Right, Witness, Expected, _Last) ->
    Expected = bounded_document_perf_native:probe(Case, Left, Right, Witness),
    loop(N - 1, Case, Left, Right, Witness, Expected, Expected).

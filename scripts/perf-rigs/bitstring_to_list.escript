#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work bitstring_to_list consumer. Every result is checked against an
%% independent byte sequence; the original populated dictionary survives all
%% calls. Whole-command measurements include boot, compilation and validation.
main([Shape, LengthText, CallsText]) ->
    1 = erlang:system_info(schedulers),
    Length = list_to_integer(LengthText),
    Calls = list_to_integer(CallsText),
    true = (Length >= 0 andalso Length =< 65536),
    true = (Calls =:= 4 orelse Calls =:= 128),
    Bytes = case Length of
        0 -> [];
        _ -> [I rem 251 || I <- lists:seq(0, Length - 1)]
    end,
    Binary = list_to_binary(Bytes),
    {Input, Expected, TailBits} = input(Shape, Length, Binary, Bytes),
    Retained = lists:seq(1, 4096),
    undefined = put(bitstring_to_list_retained_state, Retained),
    ExpectedDigest = erlang:phash2(Expected, 16#100000000),
    {Completed, LastDigest} = calls(Calls, Input, Expected, 0),
    Calls = Completed,
    ExpectedDigest = LastDigest,
    ActualRetained = get(bitstring_to_list_retained_state),
    ExpectedRetained = lists:seq(1, 4096),
    true = (ActualRetained =:= ExpectedRetained),
    Erased = erase(bitstring_to_list_retained_state),
    true = (Erased =:= ExpectedRetained),
    io:format(
        "schema=dreamvm-perf-v1 workload=bitstring-to-list shape=~s bytes=~B "
        "tail_bits=~B requested=~B completed=~B whole_bytes=~B "
        "converted_bits=~B dictionary_elements=4096 full_graph_verified=true "
        "dictionary_verified=true last_result_digest=~B expected_result_digest=~B~n",
        [Shape, Length, TailBits, Calls, Completed, Calls * Length,
         Calls * (8 * Length + TailBits), LastDigest, ExpectedDigest]
    ),
    io:format("work_digest=bitstring-to-list:~s:~B:~B:4096~n",
              [Shape, Length, Completed]).

input("aligned", _Length, Binary, Bytes) ->
    {Binary, Bytes, 0};
input("unaligned", Length, Binary, Bytes) ->
    Parent = <<1:1, Binary/binary, 0:7>>,
    <<_:1, View:Length/binary, _:7>> = Parent,
    {View, Bytes, 0};
input("partial7", _Length, Binary, Bytes) ->
    {<<Binary/binary, 91:7>>, Bytes ++ [<<91:7>>], 7}.

calls(1, Input, Expected, Completed) ->
    Result = erlang:bitstring_to_list(Input),
    true = (Result =:= Expected),
    {Completed + 1, erlang:phash2(Result, 16#100000000)};
calls(Remaining, Input, Expected, Completed) ->
    Result = erlang:bitstring_to_list(Input),
    true = (Result =:= Expected),
    calls(Remaining - 1, Input, Expected, Completed + 1).

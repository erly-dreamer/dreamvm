#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work real BEAM consumer for the private ETF DecodeCopy candidate.
main([Row]) ->
    1 = erlang:system_info(schedulers),
    {PayloadBytes, Calls} = row(Row),
    Payload = binary:copy(<<16#A5, 16#3C, 16#E7, 16#19>>, PayloadBytes div 4),
    Expected = {etf_copy_window, Payload, 17},
    Wire = term_to_binary(Expected),
    WireBytes = byte_size(Wire),
    case Row of
        "small-control" -> true = WireBytes < 32768;
        "window32k" -> true = (WireBytes > 32768 andalso WireBytes =< 65536)
    end,
    ExpectedDigest = erlang:phash2(Expected, 16#100000000),
    {Completed, Last} = decode_loop(Calls, Wire, Expected, 0),
    Calls = Completed,
    ExpectedDigest = erlang:phash2(Last, 16#100000000),
    io:format(
        "schema=dreamvm-perf-v1 workload=etf-copy-window row=~s "
        "payload_bytes=~B wire_bytes=~B requested=~B completed=~B "
        "decoded_payload_bytes=~B full_result_verified=true "
        "setup_term_to_binary=once_before_loop~n",
        [Row, PayloadBytes, WireBytes, Calls, Completed, PayloadBytes * Completed]
    ),
    io:format("work_digest=etf-copy-window:~s:~B:~B:~B:~B~n",
              [Row, PayloadBytes, WireBytes, Completed, ExpectedDigest]);
main(_) -> erlang:error(usage).

row("small-control") -> {1024, 8192};
row("window32k") -> {32760, 8192}.

decode_loop(1, Wire, Expected, Completed) ->
    Result = erlang:binary_to_term(Wire),
    true = (Result =:= Expected),
    {Completed + 1, Result};
decode_loop(Remaining, Wire, Expected, Completed) ->
    Result = erlang:binary_to_term(Wire),
    true = (Result =:= Expected),
    decode_loop(Remaining - 1, Wire, Expected, Completed + 1).

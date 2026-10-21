#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work real BEAM consumers for ETF input staging.
%% The original small-control/window32k rows keep their original inputs.
main(["encode-control" = Row]) ->
    1 = erlang:system_info(schedulers),
    {Expected, Wire, Calls} = retained_input_row("large-aligned"),
    WireBytes = byte_size(Wire),
    ExpectedDigest = erlang:phash2(Wire, 16#100000000),
    {reductions, Before} = process_info(self(), reductions),
    {Completed, Last} = encode_loop(Calls, Expected, Wire, 0),
    {reductions, After} = process_info(self(), reductions),
    Calls = Completed,
    ExpectedDigest = erlang:phash2(Last, 16#100000000),
    io:format(
        "schema=dreamvm-perf-v1 workload=etf-retained-input row=~s "
        "wire_bytes=~B requested=~B completed=~B reductions=~B "
        "full_result_verified=true setup_term_to_binary=once_before_loop~n",
        [Row, WireBytes, Calls, Completed, After - Before]
    ),
    io:format("work_digest=etf-retained-input:~s:~B:~B:~B~n",
              [Row, WireBytes, Completed, ExpectedDigest]);
main([Row]) when Row =:= "tiny-control"; Row =:= "large-aligned";
                 Row =:= "containers"; Row =:= "compressed";
                 Row =:= "unaligned"; Row =:= "trailing" ->
    1 = erlang:system_info(schedulers),
    {Expected, Wire, Calls} = retained_input_row(Row),
    WireBytes = byte_size(Wire),
    case Row of
        "tiny-control" -> true = WireBytes =< 64;
        _ -> true = WireBytes > 64
    end,
    ExpectedDigest = erlang:phash2(Expected, 16#100000000),
    {reductions, Before} = process_info(self(), reductions),
    {Completed, Last} = decode_loop(Calls, Wire, Expected, 0),
    {reductions, After} = process_info(self(), reductions),
    Calls = Completed,
    ExpectedDigest = erlang:phash2(Last, 16#100000000),
    io:format(
        "schema=dreamvm-perf-v1 workload=etf-retained-input row=~s "
        "wire_bytes=~B requested=~B completed=~B reductions=~B "
        "full_result_verified=true setup_term_to_binary=once_before_loop~n",
        [Row, WireBytes, Calls, Completed, After - Before]
    ),
    io:format("work_digest=etf-retained-input:~s:~B:~B:~B~n",
              [Row, WireBytes, Completed, ExpectedDigest]);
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

%% Separate rows exercise the retention decision without changing the
%% original copy-window workload. Parsing work still belongs to the decoder.
retained_input_row("tiny-control") ->
    Expected = {retained_etf_input, <<1, 2, 3, 4>>, 17},
    {Expected, term_to_binary(Expected), 8192};
retained_input_row("containers") ->
    Expected = [#{key => I, value => {I, <<1, 2, 3, 4>>, [I, I + 1]}}
                || I <- lists:seq(1, 256)],
    {Expected, term_to_binary(Expected), 1024};
retained_input_row(Row) ->
    Payload = binary:copy(<<16#A5, 16#3C, 16#E7, 16#19>>, 65536),
    Expected = {retained_etf_input, Payload, 17},
    Wire = case Row of
        "compressed" -> term_to_binary(Expected, [compressed]);
        "large-aligned" -> term_to_binary(Expected);
        "unaligned" ->
            Aligned = term_to_binary(Expected),
            Bytes = byte_size(Aligned),
            Wrapped = <<0:3, Aligned/binary, 0:5>>,
            <<_:3, Window:Bytes/binary, _:5>> = Wrapped,
            Window;
        "trailing" ->
            Aligned = term_to_binary(Expected),
            <<Aligned/binary, 16#DE, 16#AD>>
    end,
    {Expected, Wire, 1024}.

decode_loop(1, Wire, Expected, Completed) ->
    Result = erlang:binary_to_term(Wire),
    true = (Result =:= Expected),
    {Completed + 1, Result};
decode_loop(Remaining, Wire, Expected, Completed) ->
    Result = erlang:binary_to_term(Wire),
    true = (Result =:= Expected),
    decode_loop(Remaining - 1, Wire, Expected, Completed + 1).

encode_loop(1, Expected, Wire, Completed) ->
    Result = erlang:term_to_binary(Expected),
    true = (Result =:= Wire),
    {Completed + 1, Result};
encode_loop(Remaining, Expected, Wire, Completed) ->
    Result = erlang:term_to_binary(Expected),
    true = (Result =:= Wire),
    encode_loop(Remaining - 1, Expected, Wire, Completed + 1).

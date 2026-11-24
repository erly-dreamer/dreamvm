#!/usr/bin/env escript
%%! -noshell
%% Regenerates jiffy_decode_corpus.txt from the real jiffy 2.0.1 NIF.
%%
%% Usage: JIFFY_EBIN=/path/to/jiffy/ebin gen_decode_corpus.escript OUT [WIDTH]
%%
%% JIFFY_EBIN holds jiffy.beam and its jiffy.so under ../priv. OUT receives one
%% line per case: HEX-INPUT <TAB> MODE <TAB> RENDERED-RESULT. An empty input is
%% written as "-". WIDTH (default 3) bounds the exhaustive part of the corpus.
%% The parser tests in crates/dreamvm-bif-jiffy/src/parser/tests.rs replay the
%% file against the Rust port of jiffy's decoder.
main([Out | Rest]) ->
    true = code:add_patha(os:getenv("JIFFY_EBIN")),
    Width = case Rest of [W] -> list_to_integer(W); [] -> 3 end,
    Inputs = lists:usort(curated() ++ exhaustive(Width)),
    Modes = [{"plain", []}, {"trailer", [return_trailer]}, {"dedupe", [dedupe_keys]}],
    Lines = [line(Input, Mode, Opts) || Input <- Inputs, {Mode, Opts} <- Modes],
    ok = file:write_file(Out, Lines).

line(Input, Mode, Opts) ->
    [hex(Input), $\t, Mode, $\t, result(Input, Opts), $\n].

result(Input, Opts) ->
    try
        render(jiffy:decode(Input, Opts))
    catch
        error:{range, Text} -> ["range:", hex(Text)];
        error:{Pos, Kind} when is_integer(Pos), is_atom(Kind) ->
            ["error:", integer_to_list(Pos), $:, atom_to_list(Kind)]
    end.

render(null) -> "null";
render(true) -> "true";
render(false) -> "false";
render(Bin) when is_binary(Bin) -> ["s:", hex(Bin)];
render(Int) when is_integer(Int) -> ["i:", integer_to_list(Int)];
render(Float) when is_float(Float) -> ["f:", float_to_list(Float, [short])];
render(List) when is_list(List) -> ["[", lists:join(",", [render(E) || E <- List]), "]"];
render({has_trailer, Value, Rest}) -> ["trailer(", render(Value), ",", render(Rest), ")"];
render({Pairs}) when is_list(Pairs) ->
    ["{", lists:join(",", [[render(K), "=", render(V)] || {K, V} <- Pairs]), "}"].

hex(<<>>) -> "-";
hex(Bin) -> [io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin].

exhaustive(Width) ->
    Alphabet = <<"[]{},:\"1-.etn \\u0fa">>,
    lists:append([words(Alphabet, Len) || Len <- lists:seq(0, Width)]).

words(_, 0) -> [<<>>];
words(Alphabet, Len) ->
    [<<Word/binary, C>> || Word <- words(Alphabet, Len - 1), <<C>> <= Alphabet].

curated() ->
    [<<"0.00000024703282e-317">>, <<"1e-330">>, <<"-1e-400">>, <<"0.0e-400">>, <<"5e-324">>,
     <<"123456789e-340">>, <<"0.1e309">>, <<"100e307">>, <<"0.5e309">>, <<"1e-323">>,
     <<"0.00000049406564584124654e-317">>, <<"0.000000247032822920623e-317">>,
     <<"0.0000000000000000000000000000000000000000000000001e-300">>,
     <<"[1e400, 1e-400]">>, <<"{\"a\":1e400,\"a\":1}">>,
     <<"1e400">>, <<"1.5e500">>, <<"-1e400">>, <<"1e-400">>, <<"0.5e309">>, <<"9e308">>,
     <<"123456789012345678901234567890">>, <<"-123456789012345678901234567890">>,
     <<"0123">>, <<"-01">>, <<"1.">>, <<".5">>, <<"1e">>, <<"1e+">>, <<"+1">>, <<"-0">>,
     <<"-0.0">>, <<"1E5">>, <<"0e0">>, <<"1e+5">>, <<"1e-5">>, <<"1.5E-3">>,
     <<"9223372036854775807">>, <<"9223372036854775808">>, <<"-9223372036854775808">>,
     <<"-9223372036854775809">>, <<"1.7976931348623157e308">>, <<"1.7976931348623159e308">>,
     <<"4.9e-324">>, <<"2.2250738585072014e-308">>, <<"1 ">>, <<" 1">>, <<"1 2">>,
     <<"[1,2">>, <<"[1,]">>, <<"[,1]">>, <<"[ 1 , 2 ]">>, <<"{\"a\":1,}">>, <<"{\"a\"}">>,
     <<"{\"a\":}">>, <<"{a:1}">>, <<"nul">>, <<"nulx">>, <<"truee">>, <<"tru">>, <<"fals">>,
     <<"falsex">>, <<"nullnull">>, <<"[null,true,false]">>, <<"\"abc">>, <<"\"a\\x\"">>,
     <<"\"\\u12\"">>, <<"\"\\u123\"">>, <<"\"\\u12G4\"">>, <<"\"\\ud800\"">>,
     <<"\"\\ud800\\u0041\"">>, <<"\"\\ud800\\udc00\"">>, <<"\"\\udbff\\udfff\"">>,
     <<"\"\\udc00\"">>, <<"\"\\ud800x\"">>, <<"\"\\ud800\\x\"">>, <<"\"\\ud800\\u12\"">>,
     <<"\"a\nb\"">>, <<"\"a\tb\"">>, <<"\"\xff\"">>, <<"\"\xc3\"">>, <<"\"\xc3\xa9\"">>,
     <<"\"\xe2\x82\xac\"">>, <<"\"\xf0\x9f\x98\x80\"">>, <<"\"\xed\xa0\x80\"">>,
     <<"\"\xc0\x80\"">>, <<"\"\xf4\x90\x80\x80\"">>, <<"\"\xe0\x80\x80\"">>,
     <<"\"\\u00e9\\u20ac\\ud83d\\ude00\"">>, <<"\"\\/\\b\\f\\n\\r\\t\\\"\\\\\"">>,
     <<"\"\\u0000\"">>, <<"\"">>, <<"\"\\">>, <<"\"\\u">>, <<"\"\\ud800\\">>,
     <<>>, <<" ">>, <<"\n\t\r ">>, <<"[">>, <<"{">>, <<"]">>, <<"}">>, <<"[1 2]">>,
     <<"[1}">>, <<"{\"a\":1]">>, <<"{\"a\":1 \"b\":2}">>, <<"[[[]]]">>, <<"[[],[[]],{}]">>,
     <<"[1]x">>, <<"{\"a\":1}  \n">>, <<"{\"a\":1} x">>, <<"1.5.5">>, <<"-a">>, <<"[-]">>,
     <<"2e3x">>, <<"nan">>, <<"Infinity">>, <<"[1,2]]">>, <<"{}{}">>, <<"[]  []">>,
     <<"{\"a\":1,\"a\":2}">>, <<"{\"a\":1,\"b\":2,\"a\":3}">>,
     <<"{\"a\":{\"a\":1,\"a\":2},\"a\":[{\"b\":1,\"b\":2}]}">>,
     <<"{\"\":1,\"\":2}">>, <<"{\"a\":null,\"b\":[true,{\"c\":\"d\"}]}">>,
     <<"[1,2,3,4,5,6,7,8,9,10]">>, <<"[\"a\",\"b\",{\"c\":[1.5,-2]}]">>,
     <<"\t[\n1\r,\t2 ]\n">>, <<"{ \"a\" : 1 , \"b\" : [ ] , \"c\" : { } }">>,
     deep(300), deep_objects(300), <<"[", (deep(200))/binary, ",", (deep(200))/binary, "]">>].

deep(N) -> iolist_to_binary([lists:duplicate(N, $[), lists:duplicate(N, $])]).
deep_objects(N) ->
    iolist_to_binary([lists:duplicate(N, "{\"k\":"), "1", lists:duplicate(N, "}")]).

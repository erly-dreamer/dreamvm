%% Constructs whose printed source must keep its grammatical role when
%% OTP reads it back: receive endings, named funs, catch classes, binary
%% segments, strings, bitstring attributes, and folded type constants.
-module(printer_syntax).
-export([wait/0, wait_or_timeout/1, sleep/1, fact/1, classify/1,
         segments/2, utf8_prefix/1, strings/0, swap/1]).

-bits(<<5:3>>).
-bytes_and_bits(<<1, 2, 3:2>>).

-type letter() :: $a..$z.
-type flags() :: bnot 7..+7.
-type mask() :: (1 bsl 4) - 1.
-export_type([letter/0, flags/0, mask/0]).

wait() ->
    receive
        {msg, M} -> M;
        stop -> ok
    end.

wait_or_timeout(T) ->
    receive
        X -> X
    after T ->
        timeout
    end.

sleep(T) ->
    receive
    after T -> ok
    end.

fact(N) ->
    F = fun Fact(0) -> 1;
            Fact(K) -> K * Fact(K - 1)
        end,
    F(N).

classify(F) ->
    try F() of
        V -> {value, V}
    catch
        Thrown -> {thrown, Thrown};
        error:Reason -> {error, Reason};
        exit:_ -> exit;
        Class:Reason2:Stack -> {Class, Reason2, Stack}
    end.

segments(X, N) ->
    <<(X + 1):8, X:(N * 8), (-1):8, -1:8, (abs(X)):16/little>>.

utf8_prefix(<<"é"/utf8, Rest/binary>>) -> Rest;
utf8_prefix(<<"a\nb", Rest/binary>>) -> Rest.

strings() ->
    {"tab\there", "quote\"back\\slash", "é€", <<"é€"/utf8>>}.

swap(M) ->
    #{V => K || K := V <- M}.

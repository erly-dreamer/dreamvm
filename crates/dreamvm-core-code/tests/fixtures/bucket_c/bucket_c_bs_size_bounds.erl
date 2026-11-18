-module(bucket_c_bs_size_bounds).
-export([run_all/0, id/1, build_bits/1, build_bin/1]).
-compile({no_inline, [id/1, build_bits/1, build_bin/1]}).

id(X) -> X.

run_all() ->
    Pow60 = id(1) bsl 60,
    Pow100 = id(1) bsl 100,
    #{
        zero_bits => build_bits(id(0)),
        zero_bin => build_bin(id(0)),
        neg_bits => catch_build_bits(id(-1)),
        neg_bin => catch_build_bin(id(-8)),
        huge_i60_bits => catch_build_bits(Pow60),
        huge_big_bits => catch_build_bits(Pow100),
        huge_i60_bin => catch_build_bin(Pow60),
        non_int_bits => catch_build_bits(id(bad))
    }.

build_bits(Sz) ->
    <<16#FF:Sz>>.

build_bin(Sz) ->
    << <<0>> || _ <- lists:seq(1, Sz) >>.

catch_build_bits(Sz) ->
    try
        build_bits(Sz)
    catch
        Class:Reason -> {Class, Reason}
    end.

catch_build_bin(Sz) ->
    try
        <<0:Sz/unit:8>>
    catch
        Class:Reason -> {Class, Reason}
    end.

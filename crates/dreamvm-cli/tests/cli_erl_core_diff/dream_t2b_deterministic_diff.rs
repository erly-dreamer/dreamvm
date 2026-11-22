//! Differential: Large-map deterministic ETF encoding (`term_to_binary(Term, [deterministic])`)
//! against pinned OTP 29.0.5.
//!
//! Exercises `binary_SUITE:t2b_deterministic/1`'s matrix:
//! - Flat maps (<= 32 entries: 0, 1, 4, 16, 32) and HAMT maps (64, 100, 164 entries)
//! - Construction orders: forward, reverse, scrambled, and across spawned processes
//! - Portable keys (integers, bignums, floats 0.0 and -0.0, atoms, binaries, nested
//!   tuples/lists/maps) and identity-bearing keys (self(), spawn(...), make_ref())
//! - Byte-for-byte ETF equality with OTP 29.0.5 on portable maps
//! - Round-trip equality and external map decoded order under `erts_internal:cmp_term/2`

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Key = fun
        (1) -> 0;
        (2) -> -42;
        (3) -> 0.0;
        (4) -> -0.0;
        (5) -> 1.5;
        (6) -> -3.14;
        (7) -> (1 bsl 65) + 1;
        (8) -> (1 bsl 65) + 2;
        (9) -> a;
        (10) -> z;
        (11) -> foo;
        (12) -> bar;
        (13) -> <<>>;
        (14) -> <<"hello">>;
        (15) -> <<1, 2, 3>>;
        (16) -> {};
        (17) -> {a, 1};
        (18) -> {1, 2.0, <<"nested">>};
        (19) -> [];
        (20) -> [1, 2, 3];
        (21) -> ["abc", def];
        (22) -> #{};
        (23) -> #{x => 1, y => 2};
        (I) ->
            case I rem 7 of
                0 -> 1000000 + I;
                1 -> (1 bsl 70) + I;
                2 -> float(1000000 + I);
                3 -> list_to_atom("k_" ++ integer_to_list(I));
                4 -> <<"k_bin_", (integer_to_binary(I))/binary>>;
                5 -> {tuple_k, I, <<"inner">>};
                6 -> #{k => I, v => [I]}
            end
    end,
    MakeId = fun
        (1) -> {self(), 1};
        (2) -> {make_ref(), 2};
        (3) -> {spawn(fun() -> receive stop -> ok after 60000 -> ok end end), 3};
        (I) ->
            K = case I rem 4 of
                0 -> make_ref();
                1 -> spawn(fun() -> receive stop -> ok after 60000 -> ok end end);
                2 -> Key(I);
                3 -> make_ref()
            end,
            {K, I}
    end,
    DecodeExtMap = fun
        Decode(<<131, 116, 0:32>>) -> [];
        Decode(<<131, 116, Size:32, Bin/binary>>) ->
            ListBin = <<131, 108, (2 * Size):32, Bin/binary, 106>>,
            List = binary_to_term(ListBin),
            PairUp = fun PairUp([K, V | Rest]) -> [{K, V} | PairUp(Rest)]; PairUp([]) -> [] end,
            PairUp(List)
    end,
    IsSorted = fun
        Check([]) -> true;
        Check([_]) -> true;
        Check([{K1, _}, {K2, _} = H2 | T]) ->
            case erts_internal:cmp_term(K1, K2) of
                R when R < 0 -> Check([H2 | T]);
                _ -> false
            end
    end,
    Scramble = fun(List) ->
        Len = length(List),
        Tagged = [{(I * 37 + 13) rem (Len + 7), E} || {I, E} <- lists:zip(lists:seq(1, Len), List)],
        [E || {_, E} <- lists:sort(Tagged)]
    end,
    BuildSpawned = fun(Pairs) ->
        Parent = self(),
        Ref = make_ref(),
        spawn(fun() ->
            M = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, Pairs),
            Parent ! {Ref, M}
        end),
        receive
            {Ref, M} -> M
        end
    end,
    Sizes = [0, 1, 4, 16, 32, 64, 100, 164],
    lists:foreach(fun(N) ->
        PortPairs = [{Key(I), I} || I <- lists:seq(1, N)],
        MFwd = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, PortPairs),
        MRev = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, lists:reverse(PortPairs)),
        MScr = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, Scramble(PortPairs)),
        MSpw = BuildSpawned(PortPairs),
        BFwd = term_to_binary(MFwd, [deterministic]),
        BRev = term_to_binary(MRev, [deterministic]),
        BScr = term_to_binary(MScr, [deterministic]),
        BSpw = term_to_binary(MSpw, [deterministic]),
        true = (BFwd =:= BRev),
        true = (BFwd =:= BScr),
        true = (BFwd =:= BSpw),
        true = (MFwd =:= binary_to_term(BFwd)),
        Decoded = DecodeExtMap(BFwd),
        true = (length(Decoded) =:= N),
        true = IsSorted(Decoded),
        io:format("PORTABLE_~p|~s~n", [N, binary:encode_hex(erlang:md5(BFwd))])
    end, Sizes),
    lists:foreach(fun(N) ->
        IdPairs = [MakeId(I) || I <- lists:seq(1, N)],
        MFwd = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, IdPairs),
        MRev = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, lists:reverse(IdPairs)),
        MScr = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, Scramble(IdPairs)),
        MSpw = BuildSpawned(IdPairs),
        BFwd = term_to_binary(MFwd, [deterministic]),
        BRev = term_to_binary(MRev, [deterministic]),
        BScr = term_to_binary(MScr, [deterministic]),
        BSpw = term_to_binary(MSpw, [deterministic]),
        true = (BFwd =:= BRev),
        true = (BFwd =:= BScr),
        true = (BFwd =:= BSpw),
        true = (MFwd =:= binary_to_term(BFwd)),
        Decoded = DecodeExtMap(BFwd),
        true = (length(Decoded) =:= N),
        true = IsSorted(Decoded),
        [Pid ! stop || {Pid, _} <- IdPairs, is_pid(Pid), Pid =/= self()],
        io:format("IDENTITY_~p|ok~n", [N])
    end, Sizes),
    %% Full-cardinality 10,000-entry case matching binary_SUITE:t2b_deterministic
    IdPairs100 = [MakeId(I) || I <- lists:seq(1, 100)],
    IdMap100 = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, IdPairs100),
    Base10000 = maps:from_list([{I, I * I} || I <- lists:seq(1, 10000)]),
    FullMap1 = maps:merge(Base10000, IdMap100),

    IdMap100Rev = lists:foldl(fun({K, V}, Acc) -> Acc#{K => V} end, #{}, lists:reverse(IdPairs100)),
    Base10000Rev = maps:from_list([{I, I * I} || I <- lists:seq(10000, 1, -1)]),
    FullMap2 = maps:merge(Base10000Rev, IdMap100Rev),

    BinFull1 = term_to_binary(FullMap1, [deterministic]),
    BinFull2 = term_to_binary(FullMap2, [deterministic]),
    true = (BinFull1 =:= BinFull2),
    true = (FullMap1 =:= binary_to_term(BinFull1)),
    DecodedFull = DecodeExtMap(BinFull1),
    true = (length(DecodedFull) =:= maps:size(FullMap1)),
    true = IsSorted(DecodedFull),
    [Pid ! stop || {Pid, _} <- IdPairs100, is_pid(Pid), Pid =/= self()],
    io:format("FULL_CARDINALITY_10000|ok~n"),
    halt(0).
"#;

#[test]
fn t2b_deterministic_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("t2b-deterministic-diff", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM term_to_binary deterministic encoding diverged from pinned OTP",
    );
}

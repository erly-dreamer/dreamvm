-module(bucket_c_bitstring_bignum_cmp).
-export([run_all/0, id/1, test_unaligned_bitstrings/0, test_192bit_bignums/0, test_signed_zero/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

run_all() ->
    #{
        bitstrings => test_unaligned_bitstrings(),
        bignums => test_192bit_bignums(),
        signed_zero => test_signed_zero()
    }.

test_unaligned_bitstrings() ->
    %% 17-byte (136-bit) binaries differing only in byte index 16 (3 vs 4)
    Prefix = <<0,0,0,0, 0,0,0,0, 0,0,0,0, 0,0,0,0>>,
    BLeft = <<Prefix/binary, 3>>,
    BRight = <<Prefix/binary, 4>>,

    %% >128-bit unaligned slices (1-bit, 8-bit, 63-bit offsets, <8-bit trailing)
    Base = <<16#0123456789ABCDEF:64, 16#FEDCBA9876543210:64, 16#A5:8, 2#101:3>>,
    <<_:1, Slice1:127/bitstring, _/bitstring>> = Base,
    <<_:8, Slice8:120/bitstring, _/bitstring>> = Base,
    <<_:63, Slice63:64/bitstring, _/bitstring>> = Base,
    <<_:136, Tail3:3/bitstring>> = Base,

    Tail3Lt = <<2#100:3>>,
    Tail3Gt = <<2#110:3>>,

    {
        BLeft < BRight,
        BLeft =:= BRight,
        bit_size(Base),
        bit_size(Slice1),
        bit_size(Slice8),
        bit_size(Slice63),
        bit_size(Tail3),
        Tail3Lt < Tail3,
        Tail3 < Tail3Gt,
        Slice1 =/= Slice8,
        Slice8 < Base
    }.

test_192bit_bignums() ->
    One = id(1),
    Pow192 = One bsl 192,
    BigA = Pow192 + 3,
    BigB = Pow192 + 4,
    NegA = -(Pow192 + 3),
    NegB = -(Pow192 + 4),
    MaxSmall = (One bsl 60) - 1,
    JustBig = One bsl 60,
    {
        BigA < BigB,
        BigA =:= BigB,
        NegB < NegA,
        MaxSmall < JustBig,
        JustBig < BigA,
        BigA - Pow192,
        NegA + Pow192,
        BigA < 1.0e100,
        BigA == (Pow192 + 3)
    }.

test_signed_zero() ->
    PosZ = id(0.0),
    NegZ = id(-0.0),
    M = #{PosZ => pos_zero},
    MNeg = maps:put(NegZ, neg_zero, M),
    {
        PosZ == NegZ,
        PosZ =:= NegZ,
        PosZ < NegZ,
        NegZ < PosZ,
        PosZ =< NegZ,
        NegZ =< PosZ,
        PosZ == 0,
        NegZ == 0,
        PosZ =:= 0,
        maps:get(PosZ, M),
        maps:find(NegZ, M),
        maps:size(MNeg)
    }.

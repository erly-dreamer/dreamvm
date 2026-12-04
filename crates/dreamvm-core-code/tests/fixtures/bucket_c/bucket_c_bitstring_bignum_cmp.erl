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
    %% 17-byte (136-bit) binaries differing only in byte index 16 (3 vs 4).
    %% Route inputs through opaque `id/1` so `beam_ssa_opt` cannot constant-fold
    %% the >128-bit runtime comparisons.
    Prefix = id(<<0:128>>),
    BLeft = id(<<Prefix/binary, 3>>),
    BRight = id(<<Prefix/binary, 4>>),

    %% Unaligned slices of the 139-bit base: 1-, 8-, and 63-bit offsets,
    %% plus a <8-bit trailing slice
    Base = id(<<16#0123456789ABCDEF:64, 16#FEDCBA9876543210:64, 16#A5:8, 2#101:3>>),
    <<_:1, Slice1:127/bitstring, _/bitstring>> = Base,
    <<_:8, Slice8:120/bitstring, _/bitstring>> = Base,
    <<_:63, Slice63:64/bitstring, _/bitstring>> = Base,
    <<_:136, Tail3:3/bitstring>> = Base,

    Tail3Lt = id(<<2#100:3>>),
    Tail3Gt = id(<<2#110:3>>),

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
    Pow192 = id(One bsl 192),
    BigA = id(Pow192 + 3),
    BigB = id(Pow192 + 4),
    NegA = id(-(Pow192 + 3)),
    NegB = id(-(Pow192 + 4)),
    MaxSmall = id((One bsl 60) - 1),
    JustBig = id(One bsl 60),
    FloatRef = id(1.0e100),
    {
        BigA < BigB,
        BigA =:= BigB,
        NegB < NegA,
        MaxSmall < JustBig,
        JustBig < BigA,
        BigA - Pow192,
        NegA + Pow192,
        BigA < FloatRef,
        BigA == (id(Pow192) + 3)
    }.

test_signed_zero() ->
    PosZ = id(0.0),
    NegZ = id(-0.0),
    ZeroInt = id(0),
    M = id(#{PosZ => pos_zero}),
    MNeg = maps:put(NegZ, neg_zero, M),
    {
        PosZ == NegZ,
        PosZ =:= NegZ,
        PosZ < NegZ,
        NegZ < PosZ,
        PosZ =< NegZ,
        NegZ =< PosZ,
        PosZ == ZeroInt,
        NegZ == ZeroInt,
        PosZ =:= ZeroInt,
        maps:get(PosZ, M),
        maps:find(NegZ, M),
        maps:size(MNeg)
    }.

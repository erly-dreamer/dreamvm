%% Integer bit-field fixture: bs_get_integer2 / bs_put_integer over 24 sampled
%% widths spanning the 1..64-bit fast-path range plus arbitrary-precision
%% widths, at aligned and byte-straddling offsets, signed and unsigned, big-
%% and little-endian; the shifted ordinary set omits signed LE (extract_wide has it).
%%
%% DREAM's <=64-bit integer field extract/construct takes a u64-register fast
%% path (`dreamvm-core-heap` bit-syntax matching and construction) instead of
%% the arbitrary-precision BigInt accumulator. This
%% fixture drives that path through the interpreter and returns integer-valued
%% results the differential oracle pins against the pinned OTP. The existing
%% bin_match / bin_construct fixtures only reach 16-bit widths, so this covers
%% the 24/32/48/56/63/64-bit widths and the unsigned-64 bignum boundary the
%% fast path adds.
%%
%% Every exported function returns only integers / tuples / lists of them, so
%% no sub-byte bitstring escapes to the oracle (construction results are proven
%% by re-extraction and bit_size, not by returning a raw bitstring).
%%
%% OTP source (paths relative to the OTP source root) for the opcodes this drives:
%%   erts/emulator/beam/erl_bits.c:170  (get_integer_2)
%%   erts/emulator/beam/erl_bits.c:1019 (bs_put_integer)
-module(bs_u64_fastpath).

-export([extract/0, extract_wide/0, construct/0]).

%% A fixed 16-byte (128-bit) subject with a mixed, sign-bit-exercising pattern.
subject() ->
    <<16#12, 16#34, 16#56, 16#78, 16#9A, 16#BC, 16#DE, 16#F0, 16#0F, 16#ED, 16#CB, 16#A9, 16#87,
        16#65, 16#43, 16#21>>.

%% The value fed into every construction segment; the field masks it to width.
-define(CONSTRUCT_VALUE, 16#123456789ABCDEF0).

%% Swept widths: sub-byte, byte multiples, odd non-byte widths straddling
%% boundaries, and the 63/64 fixnum/bignum edge.
widths() ->
    [1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15, 16, 17, 23, 24, 25, 31, 32, 33, 40, 48, 56, 63, 64].

%% For each width, extract unsigned/signed x big/little aligned and after a
%% 3-bit leading field; the shifted set omits signed little-endian.
extract() ->
    Subj = subject(),
    [extract_one(W, Subj) || W <- widths()].

extract_one(W, Subj) ->
    <<UBe:W, _/bitstring>> = Subj,
    <<SBe:W/signed, _/bitstring>> = Subj,
    <<ULe:W/little, _/bitstring>> = Subj,
    <<SLe:W/signed-little, _/bitstring>> = Subj,
    <<_:3, UBe3:W, _/bitstring>> = Subj,
    <<_:3, SBe3:W/signed, _/bitstring>> = Subj,
    <<_:3, ULe3:W/little, _/bitstring>> = Subj,
    {W, UBe, SBe, ULe, SLe, UBe3, SBe3, ULe3}.

%% Wide fields drive DREAM's packed arbitrary-precision extraction path.
%% Repeating A5 supplies alternating sign bits and keeps every width available
%% at both offsets without making the source fixture itself enormous.
extract_wide() ->
    Subj = binary:copy(<<16#A5>>, 132),
    [extract_wide_one(W, Subj) || W <- [65, 72, 73, 256, 257, 1024]].

extract_wide_one(W, Subj) ->
    <<UBe:W, _/bitstring>> = Subj,
    <<SBe:W/signed, _/bitstring>> = Subj,
    <<ULe:W/little, _/bitstring>> = Subj,
    <<SLe:W/signed-little, _/bitstring>> = Subj,
    <<_:3, UBe3:W, _/bitstring>> = Subj,
    <<_:3, SBe3:W/signed, _/bitstring>> = Subj,
    <<_:3, ULe3:W/little, _/bitstring>> = Subj,
    <<_:3, SLe3:W/signed-little, _/bitstring>> = Subj,
    {W, UBe, SBe, ULe, SLe, UBe3, SBe3, ULe3, SLe3}.

%% For each width, construct big/little/signed segments and prove them by
%% re-extraction (unsigned, big-read-of-little-bytes to pin byte order, and
%% signed) plus bit_size. All results are integers.
construct() ->
    [construct_one(W) || W <- widths()].

construct_one(W) ->
    V = ?CONSTRUCT_VALUE,
    Be = <<V:W>>,
    Le = <<V:W/little>>,
    <<RUnsignedBig:W>> = Be,
    %% Read the little-endian-constructed bytes back as BIG-endian: this differs
    %% from RUnsignedBig exactly when byte order matters, pinning the LE layout.
    <<RLittleAsBig:W>> = Le,
    <<RSignedBig:W/signed>> = Be,
    %% Unaligned destination: a 3-bit prefix shifts the field off the byte
    %% boundary, then re-extract past the same prefix.
    Un = <<5:3, V:W>>,
    <<_:3, RUnaligned:W>> = Un,
    {W, RUnsignedBig, RLittleAsBig, RSignedBig, bit_size(Be), RUnaligned}.

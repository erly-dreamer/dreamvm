%% Real ETF entries for fenced traversal, accounting and receiver-local identity.
-module(fenced_etf_encode).
-compile(no_inline).
-export([size/1, size/2, encode/1, encode/2, iovec/1, iovec/2,
         retained_self_message/1, iovec_identity/1,
         iovec_subbinary_identity/1, iovec_partial_identity/1,
         iovec_unaligned/1, iovec_map_identity/2,
         iovec_literal_map_identity/0]).

size(Term) -> erlang:external_size(Term).
size(Term, Options) -> erlang:external_size(Term, Options).
encode(Term) -> term_to_binary(Term).
encode(Term, Options) -> term_to_binary(Term, Options).
iovec(Term) -> term_to_iovec(Term).
iovec(Term, Options) -> term_to_iovec(Term, Options).

%% Inspect the original value inside the receiver. process_info(messages)
%% copies its result and cannot establish the mailbox value's word identity.
retained_self_message(Term) ->
    self() ! Term,
    Encoded = term_to_binary(Term),
    receive
        Original -> {erts_debug:same(Term, Original), Encoded}
    end.

%% Keep the original source and output leaf live across an actual collection.
%% OTP external.c reuses SUB_BITS only when its full extent is the iov segment.
iovec_identity(Binary) ->
    Iovec = term_to_iovec(Binary),
    Before = contains_same(Binary, Iovec),
    true = erlang:garbage_collect(),
    {Before, contains_same(Binary, Iovec), Iovec}.

iovec_subbinary_identity(Binary) ->
    Length = byte_size(Binary) - 2,
    <<_:8, Slice:Length/binary, _:8>> = Binary,
    iovec_identity(Slice).

%% A byte-aligned partial-bit source needs a shrunken whole-byte output leaf.
iovec_partial_identity(Binary) ->
    Length = bit_size(Binary) - 3,
    <<Slice:Length/bitstring, _:3>> = Binary,
    iovec_identity(Slice).

%% An unaligned source uses the ordinary copied fallback, preserving wire bits.
iovec_unaligned(Binary) ->
    Length = bit_size(Binary) - 8,
    <<_:3, Slice:Length/bitstring, _:5>> = Binary,
    term_to_iovec(Slice).

iovec_map_identity(Map, Key) ->
    Original = map_get(Key, Map),
    Iovec = term_to_iovec(Map, [deterministic]),
    Before = contains_same(Original, Iovec),
    true = erlang:garbage_collect(),
    After = map_get(Key, Map),
    {Before, erts_debug:same(Original, After),
     contains_same(Original, Iovec), Iovec}.

contains_same(_, []) -> false;
contains_same(Source, [Head | Tail]) ->
    case erts_debug:same(Source, Head) of
        true -> true;
        false -> contains_same(Source, Tail)
    end.

%% A static HAMT with a static referenced binary reaches activated literal
%% Fragment provenance. Keep maps:get in the non-inlined runtime helper.
iovec_literal_map_identity() ->
    Map = #{
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 5,
        6 => 6,
        7 => 7,
        8 => 8,
        9 => 9,
        10 => 10,
        11 => 11,
        12 => 12,
        13 => 13,
        14 => 14,
        15 => 15,
        16 => 16,
        17 => 17,
        18 => 18,
        19 => 19,
        20 => 20,
        21 => 21,
        22 => 22,
        23 => 23,
        24 => 24,
        25 => 25,
        26 => 26,
        27 => 27,
        28 => 28,
        29 => 29,
        30 => 30,
        31 => 31,
        32 => 32,
        33 => 33,
        34 => 34,
        35 => 35,
        36 => 36,
        37 => 37,
        38 => 38,
        39 => 39,
        40 => 40,
        41 => 41,
        42 => <<"ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ">>,
        43 => 43,
        44 => 44,
        45 => 45,
        46 => 46,
        47 => 47,
        48 => 48,
        49 => 49,
        50 => 50,
        51 => 51,
        52 => 52,
        53 => 53,
        54 => 54,
        55 => 55,
        56 => 56,
        57 => 57,
        58 => 58,
        59 => 59,
        60 => 60,
        61 => 61,
        62 => 62,
        63 => 63},
    iovec_map_identity(Map, 42).

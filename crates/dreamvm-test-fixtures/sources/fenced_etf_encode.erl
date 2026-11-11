%% Real ETF entries for fenced traversal, accounting and receiver-local identity.
-module(fenced_etf_encode).
-compile(no_inline).
-export([size/1, size/2, encode/1, encode/2, iovec/1, iovec/2,
         retained_self_message/1, iovec_identity/1,
         iovec_subbinary_identity/1, iovec_partial_identity/1,
         iovec_unaligned/1, iovec_map_identity/2,
         iovec_literal_map_identity/0, suspend_then_resume/1,
         encode_receive_order/2, encode_updated/4, encode_nested_literal/1, encode_updated_nested_literal/1, encode_roundtrip/2, encode_reductions/2, decode_reductions/2, decode_unaligned_reductions/2, encode_literal_lists/0, export_admission/1, local_wrapper_edges/1, decode_error_reductions/2]).

encode_literal_lists() ->
    {term_to_binary([42, 43]),
     term_to_binary([42, 256, 99 | 7]),
     term_to_binary([42, 256, 99])}.

size(Term) -> erlang:external_size(Term).
size(Term, Options) -> erlang:external_size(Term, Options).
encode(Term) -> term_to_binary(Term).
encode(Term, Options) -> term_to_binary(Term, Options).
encode_updated(Map, Key, Value, Options) ->
    Updated = Map#{Key := Value},
    Bytes = term_to_binary(Updated, Options),
    {Bytes, binary_to_term(Bytes) =:= Updated}.
encode_roundtrip(Term, Options) -> binary_to_term(term_to_binary(Term, Options)) =:= Term.
encode_reductions(Term, Options) ->
    {reductions, Before} = process_info(self(), reductions),
    Bytes = term_to_binary(Term, Options),
    {reductions, After} = process_info(self(), reductions),
    {After - Before, Bytes}.
decode_unaligned_reductions(Bytes, Options) ->
    Length = byte_size(Bytes),
    <<_:3, Unaligned:Length/binary, _:5>> = <<0:3, Bytes/binary, 0:5>>,
    decode_reductions(Unaligned, Options).
decode_reductions(Bytes, Options) ->
    %% Materialize the configured heap before measuring codec work.
    true = erlang:garbage_collect(),
    {reductions, Before} = process_info(self(), reductions),
    Term = binary_to_term(Bytes, Options),
    {reductions, After} = process_info(self(), reductions),
    {After - Before, Term}.
decode_error_reductions(Kind, Size) ->
    Bytes = case Kind of
        tuple ->
            Prefix = binary:copy(<<106>>, Size),
            <<131, 105, (Size + 1):32, Prefix/binary, 0>>;
        local ->
            Value = binary:copy(<<7>>, Size),
            <<131, 121, Hash:32, Body/binary>> = term_to_binary(Value, [local]),
            <<131, 121, (Hash bxor 1):32, Body/binary>>
    end,
    true = erlang:garbage_collect(),
    true = erlang:yield(),
    {reductions, Before} = process_info(self(), reductions),
    Result = decode_result(Bytes, []),
    {reductions, After} = process_info(self(), reductions),
    {After - Before, Result}.

local_wrapper_edges(Size) ->
    Value = {self(), binary:copy(<<7>>, Size)},
    Local = term_to_binary(Value, [local]),
    <<131, LocalTail/binary>> = Local,
    %% decoded_size keeps the most recent LOCAL hash, replacing the outer one.
    Nested = <<131, 121, 0:32, LocalTail/binary>>,
    {Decoded, Used} = binary_to_term(<<Nested/binary, 42, 99>>, [used]),
    <<131, NilTail/binary>> = term_to_binary([], [local]),
    <<131, 121, _:32, PidBody/binary>> = term_to_binary(self(), [local]),
    %% The size pass can reject the sibling after the pending hash closes.
    SiblingResult = case decode_result(<<131, 104, 2, NilTail/binary, PidBody/binary>>, []) of
        {ok, {[], Sibling}} -> Sibling =:= self();
        {error, badarg} -> rejected
    end,
    <<131, 121, Hash:32, Body/binary>> = Local,
    Corrupt = <<131, 121, (Hash bxor 1):32, Body/binary>>,
    CorruptResult = case decode_result(Corrupt, []) of
        {ok, CorruptValue} -> {ok, CorruptValue =:= Value};
        Error -> Error
    end,
    {Decoded =:= Value, Used =:= byte_size(Nested), SiblingResult, CorruptResult}.

export_admission(Bytes) ->
    %% Keep the target names admitted independently of export availability.
    {{fenced_etf_encode, export_stub_target},
     decode_result(Bytes, [safe]),
     decode_result(Bytes, []),
     decode_result(Bytes, [safe])}.
decode_result(Bytes, Options) ->
    try {ok, binary_to_term(Bytes, Options)}
    catch Class:Reason -> {Class, Reason}
    end.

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

%% Use the same real origin for both operations. A target's deferred data must
%% not block this control request, and its source roots survive the hold.
suspend_then_resume(Target) ->
    true = erlang:suspend_process(Target),
    receive resume -> true = erlang:resume_process(Target) end,
    resumed.

%% The first mailbox value is the original resident source, not a copied
%% process_info answer. Later accepted data and converting exits retain FIFO.
encode_receive_order(Term, Count) ->
    _ = process_flag(trap_exit, true),
    self() ! Term,
    Encoded = term_to_binary(Term),
    receive
        Original -> {erts_debug:same(Term, Original), Encoded, receive_count(Count)}
    end.

receive_count(0) -> [];
receive_count(Count) ->
    receive Message -> [Message | receive_count(Count - 1)] end.

%% Nested static HAMT must use its activated physical provider, not a semantic schedule.
encode_nested_literal(Options) ->
    encode_checked(nested_literal_map(), Options).

encode_updated_nested_literal(Options) ->
    encode_updated(nested_literal_map(), 7, 99999, Options).

encode_checked(Map, Options) ->
    Bytes = term_to_binary(Map, Options),
    {Bytes, binary_to_term(Bytes) =:= Map}.

nested_literal_map() ->
    #{0 => #{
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
42 => 42,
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
63 => 63}.

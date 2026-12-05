%% OTP 27+ `json` module (pure Erlang, stdlib) encode/decode differential.
%%
%% Drives `json:encode/1` and `json:decode/1` on DREAM through the same
%% committed `otp/json.beam` C BEAM runs, then asserts byte/structural
%% equality with the OTP 29.0.1 oracle.  The motivating surface (this lane):
%%
%%   * encode key ORDERING (fixture-row snapshots; map order is unspecified),
%%   * float formatting (shortest-round-trip == ~p),
%%   * string ESCAPING (quote/backslash/control/unicode),
%%   * decode int-vs-float, surrogate pairs, whitespace tolerance,
%%   * decode ERROR shapes (json raises `error:unexpected_end` /
%%     `error:{invalid_byte, B}` -- exact reason term).
%%
%% Functions take no args and return only oracle-comparable terms (binaries,
%% integers, atoms, lists, tuples).  encode results are run through
%% `iolist_to_binary/1` so the oracle compares a flat binary, not the nested
%% iolist `json:encode/1` returns.  Map decode results are reduced to a sorted
%% key list or a single extracted value (the term-notation oracle parser has
%% no map literal).  Decode errors are caught and returned as `{error, Reason}`.
%%
%% All expected values verified against OTP 29.0.1 (mise exec -- escript);
%% recorded as `%% OTP 29.0.1:` comments below.
%%
%% OTP source: lib/stdlib/src/json.erl
%%   encode_value/2, encode_binary_escape/.., encode_float/1 (-> ~p shortest),
%%   decode_value/3, escape_string/3, hex_to_int/4, the invalid_byte raises.

-module(json_differential).

-export([
    enc_map_order/0,
    enc_map_order_bin/0,
    enc_map_order_int/0,
    enc_str_escape/0,
    enc_control/0,
    enc_unicode_raw/0,
    enc_float_pi/0,
    enc_float_one/0,
    enc_float_e21/0,
    enc_float_tenth/0,
    enc_bignum/0,
    enc_atoms/0,
    enc_nested/0,
    enc_empty_map/0,
    enc_empty_list/0,
    enc_key_int/0,
    dec_obj_keys/0,
    dec_obj_nested_val/0,
    dec_float/0,
    dec_int/0,
    dec_neg_zero_is_float/0,
    dec_str_escapes/0,
    dec_surrogate/0,
    dec_ws/0,
    dec_dup_key/0,
    dec_unicode/0,
    dec_err_eof/0,
    dec_err_trailing/0,
    dec_err_bad_array/0
]).

%% ---- encode -------------------------------------------------------------

%% Small-map ATOM-key ordering.  C BEAM stores flatmap atom keys by
%% atom-TABLE-INDEX (interning order), NOT term/string order -- see OTP
%% utils.c:1999 + compare_flatmap_atom_keys utils.c:1536.  That index order is
%% an artifact of each runtime's atom-interning sequence and is non-portable
%% across BEAM implementations (and across OTP versions, whose preloaded atom
%% sets shift indices).  C BEAM here emits c,a,b; DREAM emits a,b,c (its own
%% interning order).  Pinned as a KNOWN, PRINCIPLED divergence in the oracle:
%% the atom-keyed encode order cannot be made portable, and real JSON keys are
%% binaries/strings (enc_map_order_bin), which ARE portable.
%% OTP 29.0.1: <<"{\"c\":3,\"a\":1,\"b\":2}">>
enc_map_order() ->
    iolist_to_binary(json:encode(#{c => 3, a => 1, b => 2})).

%% Small-map BINARY-key ordering: flatmap binary keys sorted by true term
%% order in the snapshot on both engines; ordering itself is unspecified.
%% OTP 29.0.1: <<"{\"a\":1,\"b\":2,\"c\":3}">>
enc_map_order_bin() ->
    iolist_to_binary(json:encode(#{<<"c">> => 3, <<"a">> => 1, <<"b">> => 2})).

%% Small-map INTEGER-key ordering: both snapshots sort numerically (term
%% order).  json stringifies the keys; ordering itself is unspecified.
%% OTP 29.0.1: <<"{\"1\":10,\"2\":20,\"3\":30}">>
enc_map_order_int() ->
    iolist_to_binary(json:encode(#{3 => 30, 1 => 10, 2 => 20})).

%% String escaping: ", \, \n, \t.
%% OTP 29.0.1: <<"\"a\\\"b\\\\c\\nd\\te\"">>
enc_str_escape() ->
    iolist_to_binary(json:encode(<<"a\"b\\c\nd\te">>)).

%% Control characters < 0x20 -> \u00XX (uppercase hex).
%% OTP 29.0.1: <<"\"\\u0001\\u0002\\u0003\\u001F\"">>
enc_control() ->
    iolist_to_binary(json:encode(<<1, 2, 3, 31>>)).

%% Non-ASCII UTF-8 is emitted RAW (not \u-escaped).
%% OTP 29.0.1: <<34,104,195,169,108,108,111,...,34>>  ("héllo café ☃")
enc_unicode_raw() ->
    iolist_to_binary(json:encode(<<"héllo café ☃"/utf8>>)).

%% OTP 29.0.1: <<"3.14">>
enc_float_pi() ->
    iolist_to_binary(json:encode(3.14)).

%% OTP 29.0.1: <<"1.0">>
enc_float_one() ->
    iolist_to_binary(json:encode(1.0)).

%% OTP 29.0.1: <<"1.0e21">>
enc_float_e21() ->
    iolist_to_binary(json:encode(1.0e21)).

%% OTP 29.0.1: <<"0.1">>
enc_float_tenth() ->
    iolist_to_binary(json:encode(0.1)).

%% OTP 29.0.1: <<"123456789012345678901234567890">>
enc_bignum() ->
    iolist_to_binary(json:encode(123456789012345678901234567890)).

%% OTP 29.0.1: <<"[true,false,null]">>
enc_atoms() ->
    iolist_to_binary(json:encode([true, false, null])).

%% OTP 29.0.1: <<"{\"k\":[1,{\"x\":null},\"s\"]}">>
enc_nested() ->
    iolist_to_binary(json:encode(#{<<"k">> => [1, #{<<"x">> => null}, <<"s">>]})).

%% OTP 29.0.1: <<"{}">>
enc_empty_map() ->
    iolist_to_binary(json:encode(#{})).

%% OTP 29.0.1: <<"[]">>
enc_empty_list() ->
    iolist_to_binary(json:encode([])).

%% Integer map key -> stringified.  OTP 29.0.1: <<"{\"1\":2}">>
enc_key_int() ->
    iolist_to_binary(json:encode(#{1 => 2})).

%% ---- decode -------------------------------------------------------------

%% Object -> map; reduce to a sorted key list for the oracle.
%% json:decode(<<"{\"a\":1,\"b\":[2,3]}">>) -> #{<<"a">>=>1,<<"b">>=>[2,3]}
%% OTP 29.0.1: [<<"a">>,<<"b">>]
dec_obj_keys() ->
    M = json:decode(<<"{\"a\":1,\"b\":[2,3]}">>),
    lists:sort(maps:keys(M)).

%% Extract a nested array value.  OTP 29.0.1: [2,3]
dec_obj_nested_val() ->
    M = json:decode(<<"{\"a\":1,\"b\":[2,3]}">>),
    maps:get(<<"b">>, M).

%% 1.5e3 decodes to the float 1500.0 exactly.  OTP 29.0.1: true
dec_float() ->
    1500.0 =:= json:decode(<<"1.5e3">>).

%% 42 decodes to the integer 42 exactly.  OTP 29.0.1: true
dec_int() ->
    42 =:= json:decode(<<"42">>).

%% "-0.0" decodes to a float rather than integer 0; the predicate observes
%% the TYPE only; the decoded value's sign is not witnessed.  OTP 29.0.1: true
dec_neg_zero_is_float() ->
    is_float(json:decode(<<"-0.0">>)).

%% String unescaping: \n, A (=A), \".  OTP 29.0.1: <<"a\nbA\"">>
dec_str_escapes() ->
    json:decode(<<"\"a\\nb\\u0041\\\"\"">>).

%% Surrogate pair 😀 -> U+1F600 (4-byte UTF-8).
%% OTP 29.0.1: <<240,159,152,128>>
dec_surrogate() ->
    json:decode(<<"\"\\uD83D\\uDE00\"">>).

%% Whitespace tolerance.  OTP 29.0.1: [1,2]
dec_ws() ->
    json:decode(<<"  [ 1 , 2 ]  ">>).

%% Duplicate object key: LAST wins; reduce to value.  OTP 29.0.1: 2
dec_dup_key() ->
    M = json:decode(<<"{\"a\":1,\"a\":2}">>),
    maps:get(<<"a">>, M).

%% Raw multi-byte UTF-8 string passes through.  OTP 29.0.1: "café" bytes.
dec_unicode() ->
    json:decode(<<"\"café\""/utf8>>).

%% Truncated input -> error:unexpected_end.  OTP 29.0.1: {error, unexpected_end}
dec_err_eof() ->
    try
        json:decode(<<"{">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

%% Trailing garbage after a value -> error:{invalid_byte, $\s} (32).
%% OTP 29.0.1: {error, {invalid_byte, 32}}
dec_err_trailing() ->
    try
        json:decode(<<"1 2">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

%% Trailing comma in array -> error:{invalid_byte, $]} (93).
%% OTP 29.0.1: {error, {invalid_byte, 93}}
dec_err_bad_array() ->
    try
        json:decode(<<"[1,]">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

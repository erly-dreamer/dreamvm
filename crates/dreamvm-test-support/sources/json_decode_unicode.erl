%% json:decode/1 and json:encode/1 non-ASCII differential fixture.
%%
%% Proves that DREAM's bit-syntax interpreter correctly handles the
%% non-ASCII paths inside OTP 27+ `json.beam` (pure Erlang, auto-loads).
%% `json.erl` is entirely binary-pattern-matching driven: escape sequences
%% are decoded via `hex_to_int/4` (character arithmetic) and then written
%% back as `<<SAcc/binary, CP/utf8>>` (binary construction with /utf8);
%% raw multi-byte UTF-8 in the input string is matched via the `utf8t/utf8s`
%% lookup table path.  Both paths exercise DREAM's bit-syntax interp and
%% were the motivating residual for the bit-binary arc.
%%
%% Functions take no args (or binary args) and return only oracle-
%% comparable terms: byte-aligned binaries, integers, atoms, lists,
%% or tuples.  The term-notation parser cannot express map literals or
%% sub-byte bitstrings, so map results are extracted by known key bytes,
%% and round-trips are collapsed to boolean identity checks.
%%
%% All expected values were verified against OTP 29.0.1 (mise exec -- erl
%% -noshell) and are recorded as `%% OTP 29.0.1:` comments below.
%%
%% OTP source:
%%   lib/stdlib/src/json.erl  decode_value/3, escape_string/3,
%%   hex_to_int/4, utf8t/utf8s lookup tables
%%
%% Coverage: escape-sequence decode (hex_to_int/4 + /utf8 construct), raw
%% multi-byte UTF-8 input, 2/3/4-byte round trips, and a map-valued decode row.

-module(json_decode_unicode).

-export([
    decode_u00e9/0,
    decode_u4e2d/0,
    decode_u1f600_surrogate/0,
    decode_raw_utf8_2byte/0,
    decode_raw_utf8_4byte/0,
    decode_array_of_unicode/0,
    rt_2byte_utf8/0,
    rt_3byte_utf8/0,
    rt_4byte_emoji/0,
    decode_map_unicode_val/0
]).

%% Decode a JSON string containing the é escape (U+00E9 = é).
%% json:decode/1 converts \uXXXX via hex_to_int/4 then <<SAcc/binary, CP/utf8>>.
%% OTP 29.0.1: decode_u00e9() = <<195,169>>
decode_u00e9() ->
    json:decode(<<"\"\\u00e9\"">>).

%% Decode a JSON string containing the 中 escape (U+4E2D = 中, 3-byte UTF-8).
%% OTP 29.0.1: decode_u4e2d() = <<228,184,173>>
decode_u4e2d() ->
    json:decode(<<"\"\\u4e2d\"">>).

%% Decode a surrogate pair (😀 = U+1F600 = 😀, 4-byte UTF-8).
%% json.erl decodes the high-surrogate + low-surrogate pair into one codepoint
%% via `escape_string/3` -> `merge_surrogates/2`, then <<SAcc/binary, CP/utf8>>.
%% OTP 29.0.1: decode_u1f600_surrogate() = <<240,159,152,128>>
decode_u1f600_surrogate() ->
    json:decode(<<"\"\\uD83D\\uDE00\"">>).

%% Decode a JSON string that contains literal 2-byte UTF-8 (é = 0xC3 0xA9)
%% in the input binary (NOT an escape sequence).
%% json.erl takes the utf8t/utf8s table path for raw multi-byte input.
%% Input bytes: <<34, 195, 169, 34>>  (= <<$", 0xC3, 0xA9, $">>).
%% OTP 29.0.1: decode_raw_utf8_2byte() = <<195,169>>
decode_raw_utf8_2byte() ->
    json:decode(<<34, 195, 169, 34>>).

%% Decode a JSON string with literal 4-byte UTF-8 for 😀 (0xF0 0x9F 0x98 0x80).
%% OTP 29.0.1: decode_raw_utf8_4byte() = <<240,159,152,128>>
decode_raw_utf8_4byte() ->
    json:decode(<<34, 240, 159, 152, 128, 34>>).

%% Decode a JSON array of two unicode-escaped strings.
%% json:decode(<<"[\"\\u00e9\",\"\\u4e2d\"]">>) -> [<<195,169>>, <<228,184,173>>]
%% OTP 29.0.1: decode_array_of_unicode() = [<<195,169>>,<<228,184,173>>]
decode_array_of_unicode() ->
    json:decode(<<"[\"\\u00e9\",\"\\u4e2d\"]">>).

%% Round-trip a 2-byte UTF-8 binary (é = <<195,169>>) through encode/decode.
%% The check observes RECOVERY: decoding the encoder's output must return the
%% original binary. It does not pin the encoder's exact output bytes: any
%% legal string encoding that decodes back to Utf8 satisfies it.
%% OTP 29.0.1: rt_2byte_utf8() = true
rt_2byte_utf8() ->
    Utf8 = <<195, 169>>,
    Encoded = iolist_to_binary(json:encode(Utf8)),
    json:decode(Encoded) =:= Utf8.

%% Round-trip a 3-byte UTF-8 binary (中 = <<228,184,173>>).
%% OTP 29.0.1: rt_3byte_utf8() = true
rt_3byte_utf8() ->
    Utf8 = <<228, 184, 173>>,
    Encoded = iolist_to_binary(json:encode(Utf8)),
    json:decode(Encoded) =:= Utf8.

%% Round-trip a 4-byte UTF-8 binary (😀 = <<240,159,152,128>>).
%% OTP 29.0.1: rt_4byte_emoji() = true
rt_4byte_emoji() ->
    Utf8 = <<240, 159, 152, 128>>,
    Encoded = iolist_to_binary(json:encode(Utf8)),
    json:decode(Encoded) =:= Utf8.

%% Decode a JSON object with a unicode key and unicode value; extract the
%% value by the known key bytes.  The term-notation parser cannot express
%% maps, so the fixture extracts and returns the value as a binary.
%% Input: {"\\u4e2d":"\\u00e9"}  -> #{<<228,184,173>> => <<195,169>>}
%% Extract: maps:get(<<228,184,173>>, M) -> <<195,169>>
%% OTP 29.0.1: decode_map_unicode_val() = <<195,169>>
decode_map_unicode_val() ->
    M = json:decode(<<"{\"\\u4e2d\":\"\\u00e9\"}">>),
    maps:get(<<228, 184, 173>>, M).

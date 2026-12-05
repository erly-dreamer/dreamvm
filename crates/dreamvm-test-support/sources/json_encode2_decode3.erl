%% `json:encode/2` (custom encoder) and `json:decode/3` (custom decoders)
%% differential fixture.
%%
%% Extends the coverage of json_differential.erl (which covers encode/1 and
%% decode/1) to the higher-order surfaces:
%%
%%   json:encode/2 -- encoder is a fun/2 called as `Encoder(Term, Encoder)`;
%%                    it dispatches to json:encode_value/2 for default behaviour
%%                    or handles specific types itself.
%%   json:encode_key_value_list/2 -- encodes [{K,V},...] as a JSON object.
%%   json:decode/3 takes (Binary, InitAcc, Decoders) and returns
%%                    {Term, Acc, Rest} where Rest is the unconsumed tail
%%                    (<<>> only when the input was fully consumed).
%%                    Custom object_push/3, object_finish/2, array_push/2,
%%                    array_finish/2, null value, float/1, string/1 callbacks.
%%
%% Design notes:
%%   - All fixtures are 0-arity (no args) -- the encoder/decoder funs are
%%     constructed inside the function body.  They are cross-module calls
%%     into json.beam so `scheduled = true` is required (same as the rest of
%%     the json oracle entries).
%%   - Results are oracle-comparable: binaries, booleans, atoms, integers,
%%     lists/tuples of the above.  Map results are reduced to sorted key lists
%%     or extracted values.
%%   - encode/2 results are flattened via iolist_to_binary/1 for byte-exact
%%     oracle comparison.
%%
%% All expected values verified against the pinned OTP (29.1.2).
%%
%% OTP source: lib/stdlib/src/json.erl
%%   encode/2, encode_value/2, do_encode/2, encode_key_value_list/2,
%%   decode/3, parse_decoder/3, #decode{} record.

-module(json_encode2_decode3).

-export([
    enc2_custom_atom/0,
    enc2_custom_null/0,
    enc2_kv_list/0,
    enc2_nested_kv/0,
    enc2_default_passthrough/0,
    dec3_proplist/0,
    dec3_null_custom/0,
    dec3_float_custom/0,
    dec3_string_custom/0,
    dec3_array_custom/0,
    dec3_nested/0,
    dec3_rest_trailing/0
]).

%% ---- encode/2 -----------------------------------------------------------

%% Custom encoder mapping ordinary atoms to their binary representation.
%% The stock `json:encode_atom/2` already renders atoms other than
%% true/false/null as JSON strings (atom_to_binary + the string encoder), so
%% this callback performs that same conversion explicitly and the output
%% equals the default path.
%% OTP 29.0.1: <<"\"hello\"">>
enc2_custom_atom() ->
    Encoder = fun
        (V, Enc) when is_atom(V), V =/= true, V =/= false, V =/= null ->
            json:encode_value(atom_to_binary(V, utf8), Enc);
        (V, Enc) ->
            json:encode_value(V, Enc)
    end,
    iolist_to_binary(json:encode(hello, Encoder)).

%% Custom encoder that maps `undefined` -> <<"null">> (a common Elixir/OTP
%% pattern for nullable values).
%% OTP 29.0.1: <<"null">>
enc2_custom_null() ->
    Encoder = fun
        (undefined, _Enc) -> <<"null">>;
        (V, Enc) -> json:encode_value(V, Enc)
    end,
    iolist_to_binary(json:encode(undefined, Encoder)).

%% json:encode_key_value_list/2 encodes a proplist [{K,V},...] as a JSON
%% object. This fixture uses binary keys; the helper also accepts atom,
%% integer and float keys.
%% OTP 29.0.1: <<"{\"a\":1,\"b\":[true]}">>
enc2_kv_list() ->
    Encoder = fun
        ([{_, _} | _] = V, Enc) -> json:encode_key_value_list(V, Enc);
        (V, Enc) -> json:encode_value(V, Enc)
    end,
    iolist_to_binary(json:encode([{<<"a">>, 1}, {<<"b">>, [true]}], Encoder)).

%% Nested association lists (both levels routed through
%% encode_key_value_list/2); the encoded output is one JSON object nested
%% inside another.
%% OTP 29.0.1: <<"{\"outer\":{\"inner\":42}}">>
enc2_nested_kv() ->
    Encoder = fun
        ([{_, _} | _] = V, Enc) -> json:encode_key_value_list(V, Enc);
        (V, Enc) -> json:encode_value(V, Enc)
    end,
    iolist_to_binary(json:encode([{<<"outer">>, [{<<"inner">>, 42}]}], Encoder)).

%% encode/2 with default passthrough: using json:encode_value/2 as the sole
%% body of the encoder is equivalent to encode/1.
%% OTP 29.0.1: <<"[1,true,null,\"x\"]">>
enc2_default_passthrough() ->
    Encoder = fun(V, Enc) -> json:encode_value(V, Enc) end,
    iolist_to_binary(json:encode([1, true, null, <<"x">>], Encoder)).

%% ---- decode/3 -----------------------------------------------------------

%% Custom object decoder: object_push/3 prepends each member, and
%% object_finish/2 reverses that accumulated list to insertion order before
%% returning it with the untouched old accumulator.
%% OTP 29.0.1: [{<<"a">>,1},{<<"b">>,2}]
dec3_proplist() ->
    PushFun = fun(Key, Value, Acc) -> [{Key, Value} | Acc] end,
    FinFun = fun(Acc, OldAcc) -> {lists:reverse(Acc), OldAcc} end,
    Decoders = #{object_push => PushFun, object_finish => FinFun},
    {Result, _, _} = json:decode(<<"{\"a\":1,\"b\":2}">>, [], Decoders),
    Result.

%% Custom null value: the `null` key in Decoders replaces the default `null`
%% atom with any term.
%% OTP 29.0.1: undefined
dec3_null_custom() ->
    Decoders = #{null => undefined},
    {Result, _, _} = json:decode(<<"null">>, ok, Decoders),
    Result.

%% Custom float decoder: rounds the float to the nearest integer.
%% OTP 29.0.1: 4  (erlang:round(3.7) = 4)
dec3_float_custom() ->
    FloatFun = fun(B) -> erlang:round(binary_to_float(B)) end,
    Decoders = #{float => FloatFun},
    {Result, _, _} = json:decode(<<"3.7">>, ok, Decoders),
    Result.

%% Custom string decoder: converts decoded binary to a charlist.
%% OTP 29.0.1: "hello"  (i.e., [104,101,108,108,111])
dec3_string_custom() ->
    StrFun = fun(B) -> binary_to_list(B) end,
    Decoders = #{string => StrFun},
    {Result, _, _} = json:decode(<<"\"hello\"">>, ok, Decoders),
    Result.

%% Custom array decoder: array_push/2 tags each pushed value and
%% array_finish/2 unwraps those tags and tags the finished array, so omitting
%% either callback no longer reproduces the default decode result. The
%% fixture matches the finish tag and returns the payload.
%% OTP 29.1.2: [1,2,3]
dec3_array_custom() ->
    PushFun = fun(V, Acc) -> [{array, V} | Acc] end,
    FinFun = fun(Acc, OldAcc) ->
                     {{array, [V || {array, V} <- lists:reverse(Acc)]}, OldAcc}
             end,
    Decoders = #{array_push => PushFun, array_finish => FinFun},
    {{array, Payload}, _, _} = json:decode(<<"[1,2,3]">>, [], Decoders),
    Payload.

%% Nested object: both proplist-object and array callbacks active, the array
%% callbacks tagged as in dec3_array_custom so omitting either changes the
%% shape the object decoder receives. The triple pattern also pins the
%% decoded accumulator (the supplied `marker` atom, untouched by the member
%% callbacks) and a nonempty unconsumed rest, so a decode path that always
%% yields an empty accumulator and an empty rest cannot pass.
%% OTP 29.1.2: [{<<"k">>,[1,2]}]
dec3_nested() ->
    PushObj = fun(Key, Value, Acc) -> [{Key, Value} | Acc] end,
    FinObj = fun(Acc, OldAcc) -> {lists:reverse(Acc), OldAcc} end,
    PushArr = fun(V, Acc) -> [{array, V} | Acc] end,
    FinArr = fun(Acc, OldAcc) ->
                     {{array, [V || {array, V} <- lists:reverse(Acc)]}, OldAcc}
             end,
    Decoders = #{
        object_push => PushObj, object_finish => FinObj,
        array_push => PushArr, array_finish => FinArr
    },
    {[{Key, {array, Arr}}], marker, <<" tail">>} =
        json:decode(<<"{\"k\":[1,2]} tail">>, marker, Decoders),
    [{Key, Arr}].

%% decode/3 returns {Value, Acc, Rest} where Rest is the unconsumed tail.
%% Use a value followed by a space and a bare token (`42 rest`): the tail is
%% mixed whitespace and non-whitespace, so decode/1 rejects the same input
%% as trailing garbage (whitespace alone it accepts), while decode/3
%% returns the tail verbatim for exact comparison.
%% OTP 29.1.2: <<" rest">>
dec3_rest_trailing() ->
    {_Value, _Acc, Rest} = json:decode(<<"42 rest">>, ok, #{}),
    Rest.

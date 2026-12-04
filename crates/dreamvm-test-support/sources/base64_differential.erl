%% OTP `base64` module differential fixture.
%%
%% Sweeps the base64 families through their arity-1 forms plus the urlsafe
%% and padding arity-2 encode/decode variants; the option-bearing MIME and
%% string arities (the /2 forms) are not exercised. `base64` is pure Erlang
%% with no BIF overrides; the committed `otp/base64.beam` is loaded by
%% interp_oracle_dual_engine_otp29.rs before this fixture.
%%
%% Covered: encode/1, encode/2 and decode/1, decode/2 (urlsafe + padding
%% options); mime_decode/1 (skips non-base64 chars / whitespace);
%% encode_to_string/1, decode_to_string/1, mime_decode_to_string/1;
%% round-trip identity (standard + urlsafe + no-padding); and the error
%% shapes bad input -> badarg, bad padding -> badarith.
%%
%% All expected values verified live (mise exec -- erl -noshell) and recorded
%% as `%% OTP 29.0.1:` comments below.
%%
%% OTP source: lib/stdlib/src/base64.erl
%%   encode/1,2, decode/1,2, mime_decode/1,2,
%%   encode_to_string/1,2, decode_to_string/1,2, mime_decode_to_string/1,2

-module(base64_differential).

-export([
    enc_empty/0,
    enc_1byte/0,
    enc_2byte/0,
    enc_3byte/0,
    enc_hello/0,
    enc_man/0,
    enc_ma/0,
    enc_m/0,
    enc_std_plus_char/0,
    enc_std_slash_char/0,
    enc2_urlsafe/0,
    enc2_nopad_1byte/0,
    enc2_nopad_2byte/0,
    enc2_nopad_3byte/0,
    enc2_urlsafe_nopad/0,
    enc_string_input/0,
    dec_empty/0,
    dec_aaaa/0,
    dec_hello/0,
    dec_man/0,
    dec_ma_pad/0,
    dec_m_pad/0,
    dec_string_input/0,
    dec2_urlsafe/0,
    dec2_nopad/0,
    dec2_urlsafe_nopad/0,
    mime_spaces/0,
    mime_newline/0,
    mime_tab/0,
    mime_empty/0,
    enc_to_str/0,
    dec_to_str/0,
    mime_dec_to_str/0,
    rt_standard/0,
    rt_urlsafe/0,
    rt_nopad/0,
    err_bad_input/0,
    err_bad_padding/0,
    err_too_short/0,
    err_missing_padding/0
]).

%% ---- encode/1 -----------------------------------------------------------

%% OTP 29.0.1: <<>>
enc_empty() -> base64:encode(<<>>).

%% OTP 29.0.1: <<"AQ==">>
enc_1byte() -> base64:encode(<<1>>).

%% OTP 29.0.1: <<"AQI=">>
enc_2byte() -> base64:encode(<<1, 2>>).

%% OTP 29.0.1: <<"AQID">>
enc_3byte() -> base64:encode(<<1, 2, 3>>).

%% OTP 29.0.1: <<"aGVsbG8=">>
enc_hello() -> base64:encode(<<"hello">>).

%% OTP 29.0.1: <<"TWFu">>
enc_man() -> base64:encode(<<"Man">>).

%% OTP 29.0.1: <<"TWE=">>
enc_ma() -> base64:encode(<<"Ma">>).

%% OTP 29.0.1: <<"TQ==">>
enc_m() -> base64:encode(<<"M">>).

%% Bytes 251,239 produce a `+` char in the standard alphabet.
%% OTP 29.0.1: <<"++8=">>
enc_std_plus_char() -> base64:encode(<<251, 239>>).

%% Bytes 239,255,254 produce a `/` char in the standard alphabet.
%% OTP 29.0.1: <<"7//+">>
enc_std_slash_char() -> base64:encode(<<239, 255, 254>>).

%% ---- encode/2 options ---------------------------------------------------

%% urlsafe replaces `+` with `-` and `/` with `_`.
%% Bytes 251,239: standard "++8=" -> urlsafe "--8=".
%% OTP 29.0.1: <<"--8=">>
enc2_urlsafe() -> base64:encode(<<251, 239>>, #{mode => urlsafe}).

%% padding => false: omits the `=` pad chars (1-byte input -> 2 output chars).
%% OTP 29.0.1: <<"AQ">>
enc2_nopad_1byte() -> base64:encode(<<1>>, #{padding => false}).

%% OTP 29.0.1: <<"AQI">>
enc2_nopad_2byte() -> base64:encode(<<1, 2>>, #{padding => false}).

%% 3-byte input is already a full group; no padding added regardless.
%% OTP 29.0.1: <<"AQID">>
enc2_nopad_3byte() -> base64:encode(<<1, 2, 3>>, #{padding => false}).

%% Both options together.
%% OTP 29.0.1: <<"--8">>
enc2_urlsafe_nopad() -> base64:encode(<<251, 239>>, #{mode => urlsafe, padding => false}).

%% String input also accepted.
%% OTP 29.0.1: <<"aGVsbG8=">>
enc_string_input() -> base64:encode("hello").

%% ---- decode/1 -----------------------------------------------------------

%% OTP 29.0.1: <<>>
dec_empty() -> base64:decode(<<>>).

%% OTP 29.0.1: <<0,0,0>>
dec_aaaa() -> base64:decode(<<"AAAA">>).

%% OTP 29.0.1: <<"hello">>
dec_hello() -> base64:decode(<<"aGVsbG8=">>).

%% OTP 29.0.1: <<"Man">>
dec_man() -> base64:decode(<<"TWFu">>).

%% OTP 29.0.1: <<"Ma">>
dec_ma_pad() -> base64:decode(<<"TWE=">>).

%% OTP 29.0.1: <<"M">>
dec_m_pad() -> base64:decode(<<"TQ==">>).

%% String input also accepted; result is always a binary.
%% OTP 29.0.1: <<"hello">>
dec_string_input() -> base64:decode("aGVsbG8=").

%% ---- decode/2 options ---------------------------------------------------

%% Decode url-safe alphabet (- and _ instead of + and /).
%% Bytes 251,239 encoded with urlsafe is "--8=".
%% OTP 29.0.1: <<251,239>>
dec2_urlsafe() -> base64:decode(<<"--8=">>, #{mode => urlsafe}).

%% Decode without padding (unpadded 1-byte encode = "AQ").
%% OTP 29.0.1: <<1>>
dec2_nopad() -> base64:decode(<<"AQ">>, #{padding => false}).

%% URL-safe + no padding.
%% OTP 29.0.1: <<251,239>>
dec2_urlsafe_nopad() -> base64:decode(<<"--8">>, #{mode => urlsafe, padding => false}).

%% ---- mime_decode/1 ------------------------------------------------------

%% mime_decode skips spaces (non-base64 chars) between valid chars.
%% OTP 29.0.1: <<"hello">>
mime_spaces() -> base64:mime_decode(<<"aGVs bG8=">>).

%% mime_decode skips newlines.
%% OTP 29.0.1: <<"hello">>
mime_newline() -> base64:mime_decode(<<"aGVs\nbG8=">>).

%% mime_decode skips tabs.
%% OTP 29.0.1: <<"hello">>
mime_tab() -> base64:mime_decode(<<"aGVs\tbG8=">>).

%% OTP 29.0.1: <<>>
mime_empty() -> base64:mime_decode(<<>>).

%% ---- string variants ----------------------------------------------------

%% OTP 29.0.1: "aGVsbG8="
enc_to_str() -> base64:encode_to_string(<<"hello">>).

%% OTP 29.0.1: "hello"
dec_to_str() -> base64:decode_to_string(<<"aGVsbG8=">>).

%% OTP 29.0.1: "hello"
mime_dec_to_str() -> base64:mime_decode_to_string(<<"aGVs bG8=">>).

%% ---- round-trips --------------------------------------------------------

%% RT identity: decode(encode(Bin)) == Bin.
%% OTP 29.0.1: true
rt_standard() ->
    Bin = <<"Man is distinguished, not only by his reason">>,
    base64:decode(base64:encode(Bin)) =:= Bin.

%% URL-safe round-trip.
%% OTP 29.0.1: true
rt_urlsafe() ->
    Bin = <<"Man is distinguished, not only by his reason">>,
    base64:decode(base64:encode(Bin, #{mode => urlsafe}), #{mode => urlsafe}) =:= Bin.

%% No-padding round-trip.
%% OTP 29.0.1: true
rt_nopad() ->
    Bin = <<"Man is distinguished, not only by his reason">>,
    base64:decode(
        base64:encode(Bin, #{padding => false}),
        #{padding => false}
    ) =:= Bin.

%% ---- error shapes -------------------------------------------------------

%% decode with invalid byte at the very first position -> error:badarg.
%% `!` (0x21) is not in the base64 alphabet.
%% OTP 29.0.1: {error,badarg}
err_bad_input() ->
    try
        base64:decode(<<"!Q==">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

%% Bad padding position (A followed by three `=`) -> error:badarith.
%% A single base64 char encodes 6 bits; you need at least 2 to produce a
%% byte, so one char + three `=` is arithmetically impossible.
%% OTP 29.0.1: {error,badarith}
err_bad_padding() ->
    try
        base64:decode(<<"A===">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

%% Single char input (too short for any complete group) -> error:function_clause.
%% OTP 29.0.1: {error,function_clause}
err_too_short() ->
    try
        base64:decode(<<"Q">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

%% Input whose length is not a multiple of 4 and no `padding => false` option
%% -> error:missing_padding.
%% OTP 29.0.1: {error,missing_padding}
err_missing_padding() ->
    try
        base64:decode(<<"aGVsbG8">>),
        no_error
    catch
        error:Reason -> {error, Reason}
    end.

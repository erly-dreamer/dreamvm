%% OTP `string` (Unicode-aware, post-OTP-20 grapheme API) differential fixture.
%%
%% Drives the modern grapheme-cluster `string` surface on DREAM through the
%% committed otp/string.beam + its pure-Erlang deps (unicode_util, unicode,
%% binary, lists). The `string` module is real OTP stdlib bytecode; the only
%% native surface underneath is `unicode:characters_to_*` (a DREAM BIF) plus
%% the ordinary interpreter. So a divergence here roots in either a DREAM BIF
%% or an interpreter-level execution gap, never in a DREAM reimplementation of
%% `string` itself.
%%
%% Each function returns the raw `string:*` result so the oracle pins the exact
%% OTP 29.0.1 value (captured via `mise exec -- escript`, recorded inline).
%%
%% Result-shape notes for the term-notation oracle:
%%   - grapheme lists mix integers and sub-lists ([97,769] etc.) and string
%%     sub-binaries -- represented directly in term notation.
%%   - to_integer/to_float return {Num, RestString} | {error, Reason}.
%%
%% OTP source: lib/stdlib/src/string.erl, lib/stdlib/src/unicode_util.erl.

-module(string_differential).

-export([
    len_combining/0,
    len_zwj_emoji/0,
    len_regional/0,
    len_crlf/0,
    len_plain/0,
    len_binary_multibyte/0,
    graphemes_combining/0,
    graphemes_crlf/0,
    next_grapheme_combining/0,
    next_codepoint_bin/0,
    casefold_eszett/0,
    casefold_sigma/0,
    casefold_ascii/0,
    uppercase_eszett/0,
    uppercase_ascii/0,
    lowercase_ascii/0,
    lowercase_turkish_dotted/0,
    titlecase_dz/0,
    equal_nocase/0,
    equal_casefold/0,
    equal_plain_false/0,
    to_integer_rest/0,
    to_integer_sign/0,
    to_integer_plus/0,
    to_integer_garbage/0,
    to_integer_leadingws/0,
    to_float_rest/0,
    to_float_noint/0,
    to_float_neg/0,
    jaro_martha/0,
    jaro_zero/0,
    jaro_identical/0,
    slice_combining/0,
    slice_len/0,
    trim_both/0,
    trim_leading/0,
    pad_leading/0,
    pad_trailing/0,
    take_alpha/0,
    take_complement/0,
    split_all/0,
    split_first/0,
    lexemes_multisep/0,
    nth_lexeme/0,
    find_leading/0,
    find_trailing/0,
    prefix_match/0,
    prefix_nomatch/0,
    replace_all/0,
    reverse_combining/0,
    dynamic_apply_loaded_module/0,
    uppercase_sigma/0,
    lowercase_sigma_upper/0,
    uppercase_final_sigma/0,
    casefold_final_sigma/0,
    uppercase_dz_digraph/0,
    find_after_emoji/0,
    find_after_combining/0,
    replace_all_result_shape/0,
    equal_nfc_decomposed/0,
    equal_nfd_decomposed/0
]).

%% --- dynamic apply into a loaded BEAM module (apply-opcode regression) ---

%% `unicode_util:Norm(Bin)` with `Norm` bound to a variable compiles to the
%% `{apply,1}` opcode -- exactly the shape `string:equal/4`'s casefold path
%% emits for `unicode_util:Norm(A0)`. The Apply / ApplyLast handlers used to
%% resolve the target module only via `proc_ctx.module_table`; when Apply ran
%% inside a recursive dispatch_loop with no proc_ctx (the equal/4 casefold
%% case), the loaded `unicode_util` was found only on `process.module_table`,
%% so the dynamic apply surfaced as `undef` while the static
%% `unicode_util:casefold/1` call_ext (which already had the fallback)
%% resolved fine. The fix adds the same `process.module_table` fallback to
%% both apply opcodes.
%%
%% OTP 29.0.1: [103|<<114,111,195,159>>]
dynamic_apply_loaded_module() ->
    Norm = casefold,
    unicode_util:Norm(<<"groß"/utf8>>).

%% --- length: grapheme clusters, not codepoints ---

%% OTP 29.0.1: 1   ('a' + U+0301 combining acute = one grapheme)
len_combining() -> string:length([$a, 16#301]).

%% OTP 29.0.1: 1   (man-woman-girl family via ZWJ joins = one grapheme)
len_zwj_emoji() -> string:length(<<"👨‍👩‍👧"/utf8>>).

%% OTP 29.0.1: 1   (regional indicators S+E = one flag grapheme)
len_regional() -> string:length(<<"🇸🇪"/utf8>>).

%% OTP 29.0.1: 3   (CR, LF do NOT cluster in OTP's unicode_util: a,\r\n... = 3)
len_crlf() -> string:length(<<"a\r\nb">>).

%% OTP 29.0.1: 5
len_plain() -> string:length(<<"hello"/utf8>>).

%% OTP 29.0.1: 5   (é is one codepoint/grapheme)
len_binary_multibyte() -> string:length(<<"héllo"/utf8>>).

%% --- to_graphemes / next_grapheme / next_codepoint ---

%% OTP 29.0.1: [[97,769],98]
graphemes_combining() -> string:to_graphemes([$a, 16#301, $b]).

%% OTP 29.0.1: [97,"\r\n",98]  i.e. [97,[13,10],98]
graphemes_crlf() -> string:to_graphemes(<<"a\r\nb">>).

%% OTP 29.0.1: [[97,769],98]  (cluster at the head, rest as a list)
next_grapheme_combining() -> string:next_grapheme([$a, 16#301, $b]).

%% OTP 29.0.1: [104|<<"i">>]  (next_codepoint on a binary; improper cons)
next_codepoint_bin() -> string:next_codepoint(<<"hi">>).

%% --- casefold / case mapping (full folding) ---

%% OTP 29.0.1: <<"gross">>   (eszett full-folds to "ss")
casefold_eszett() -> string:casefold(<<"groß"/utf8>>).

%% OTP 29.0.1: <<206,177,207,131>>  (final-sigma stays sigma under casefold)
casefold_sigma() -> string:casefold(<<"ΑΣ"/utf8>>).

%% OTP 29.0.1: <<"hello">>
casefold_ascii() -> string:casefold(<<"HeLLo">>).

%% OTP 29.0.1: <<"GROSS">>   (eszett uppercases to "SS")
uppercase_eszett() -> string:uppercase(<<"groß"/utf8>>).

%% OTP 29.0.1: <<"HELLO">>
uppercase_ascii() -> string:uppercase(<<"hello">>).

%% OTP 29.0.1: <<"hello">>
lowercase_ascii() -> string:lowercase(<<"HELLO">>).

%% OTP 29.0.1: <<105,204,135>>  (capital dotted I -> i + combining dot above)
lowercase_turkish_dotted() -> string:lowercase(<<"İ"/utf8>>).

%% OTP 29.0.1: <<199,133>>  (DZ digraph titlecases to Dz, U+01C5)
titlecase_dz() -> string:titlecase(<<"ǆ"/utf8>>).

%% --- equal with case insensitivity ---

%% OTP 29.0.1: true
equal_nocase() -> string:equal(<<"ABC">>, <<"abc">>, true).

%% OTP 29.0.1: true   (casefold full-fold: "groß" == "GROSS")
equal_casefold() -> string:equal(<<"groß"/utf8>>, <<"GROSS">>, true, casefold).

%% OTP 29.0.1: false
equal_plain_false() -> string:equal(<<"abc">>, <<"abd">>).

%% --- to_integer / to_float: {Num, Rest} | {error, Reason} ---

%% OTP 29.0.1: {123,"abc"}
to_integer_rest() -> string:to_integer("123abc").

%% OTP 29.0.1: {error,no_integer}  (leading whitespace not consumed)
to_integer_sign() -> string:to_integer("  -42x").

%% OTP 29.0.1: {7,[]}
to_integer_plus() -> string:to_integer("+7").

%% OTP 29.0.1: {error,no_integer}
to_integer_garbage() -> string:to_integer("abc").

%% OTP 29.0.1: {error,no_integer}
to_integer_leadingws() -> string:to_integer(<<"  9">>).

%% OTP 29.0.1: {3.5,"xyz"}
to_float_rest() -> string:to_float("3.5xyz").

%% OTP 29.0.1: {error,no_float}   (a bare integer is not a float)
to_float_noint() -> string:to_float("42").

%% OTP 29.0.1: {-2.5,[]}
to_float_neg() -> string:to_float("-2.5").

%% --- jaro_similarity: exact float ---

%% OTP 29.0.1: 0.9444444444444445
jaro_martha() -> string:jaro_similarity("MARTHA", "MARHTA").

%% OTP 29.0.1: 0.0
jaro_zero() -> string:jaro_similarity("abc", "xyz").

%% OTP 29.0.1: 1.0
jaro_identical() -> string:jaro_similarity("same", "same").

%% --- slice / trim / pad / take on grapheme boundaries ---

%% OTP 29.0.1: "bc"   (slice past the [a + combining] grapheme)
slice_combining() -> string:slice([$a, 16#301, $b, $c], 1).

%% OTP 29.0.1: <<"ell">>
slice_len() -> string:slice(<<"hello">>, 1, 3).

%% OTP 29.0.1: <<"hi">>
trim_both() -> string:trim(<<"  hi  ">>).

%% OTP 29.0.1: <<"hi  ">>
trim_leading() -> string:trim(<<"  hi  ">>, leading).

%% OTP 29.0.1: ["  ",<<"x">>]
pad_leading() -> string:pad(<<"x">>, 3, leading).

%% OTP 29.0.1: [<<"x">>,"  "]
pad_trailing() -> string:pad(<<"x">>, 3, trailing).

%% OTP 29.0.1: {<<"abc">>,<<"123">>}
take_alpha() -> string:take(<<"abc123">>, lists:seq($a, $z)).

%% OTP 29.0.1: {<<"123">>,<<"abc">>}  (complement = true)
take_complement() -> string:take(<<"123abc">>, lists:seq($a, $z), true).

%% OTP 29.0.1: [<<"a">>,<<"b">>,<<"c">>]
split_all() -> string:split(<<"a,b,c">>, <<",">>, all).

%% OTP 29.0.1: [<<"a">>,<<"b,c">>]
split_first() -> string:split(<<"a,b,c">>, <<",">>).

%% OTP 29.0.1: [<<"a">>,<<"b">>,<<"c">>]   (multiple separators collapse)
lexemes_multisep() -> string:lexemes(<<"a b  c">>, " ").

%% OTP 29.0.1: <<"b">>
nth_lexeme() -> string:nth_lexeme(<<"a b c">>, 2, " ").

%% OTP 29.0.1: <<"world">>
find_leading() -> string:find(<<"hello world">>, <<"wor">>).

%% OTP 29.0.1: <<"lo">>   (trailing direction finds the last match)
find_trailing() -> string:find(<<"hello">>, <<"l">>, trailing).

%% OTP 29.0.1: <<"llo">>
prefix_match() -> string:prefix(<<"hello">>, <<"he">>).

%% OTP 29.0.1: nomatch
prefix_nomatch() -> string:prefix(<<"hello">>, <<"xy">>).

%% OTP 29.0.1: [<<"a">>,<<"-">>,<<"b">>,<<"-">>,<<"c">>]
replace_all() -> string:replace(<<"a.b.c">>, <<".">>, <<"-">>, all).

%% OTP 29.0.1: [[97,769]]  (the grapheme cluster stays intact)
reverse_combining() -> string:reverse([$a, 16#301]).

%% --- additional case mapping: Greek sigma ---

%% OTP 29.0.1: <<206,163>>  (sigma U+03C3 -> uppercase sigma U+03A3)
uppercase_sigma() ->
    string:uppercase(unicode:characters_to_binary([16#03C3])).

%% OTP 29.0.1: <<207,131>>  (uppercase sigma U+03A3 -> lowercase sigma U+03C3)
lowercase_sigma_upper() ->
    string:lowercase(unicode:characters_to_binary([16#03A3])).

%% OTP 29.0.1: <<206,163>>  (final sigma U+03C2 uppercases to U+03A3, same as U+03C3)
uppercase_final_sigma() ->
    string:uppercase(unicode:characters_to_binary([16#03C2])).

%% OTP 29.0.1: <<207,131>>  (casefold final sigma -> lowercase sigma, NOT final sigma)
casefold_final_sigma() ->
    string:casefold(unicode:characters_to_binary([16#03C2])).

%% OTP 29.0.1: <<199,132>>  (DZ digraph U+01C6 uppercases to DZ U+01C4 = <<199,132>>)
uppercase_dz_digraph() ->
    string:uppercase(unicode:characters_to_binary([16#01C6])).

%% --- string:find on grapheme/codepoint boundaries ---

%% OTP 29.0.1: <<120,121,122>>  (find "xy" after an emoji codepoint)
find_after_emoji() ->
    Str = unicode:characters_to_binary([16#1F600, $x, $y, $z]),
    string:find(Str, <<"xy">>).

%% OTP 29.0.1: <<98,99>>  (find "bc" after a combining-mark grapheme)
find_after_combining() ->
    Str = unicode:characters_to_binary([16#0061, 16#0301, $b, $c]),
    string:find(Str, <<"bc">>).

%% --- string:replace result shape ---

%% OTP 29.0.1: [<<"a">>,<<"-">>,<<"b">>,<<"-">>,<<"c">>]
%%   (replace all commas; result is a list of binaries)
replace_all_result_shape() ->
    string:replace(<<"a,b,c">>, <<",">>, <<"-">>, all).

%% --- string:equal/4 with NFC/NFD normalization ---

%% OTP 29.0.1: true  (a+acute NFC == precomposed a-acute)
equal_nfc_decomposed() ->
    string:equal(<<97,204,129>>, <<195,161>>, false, nfc).

%% OTP 29.0.1: true  (same pair, NFD normalization)
equal_nfd_decomposed() ->
    string:equal(<<97,204,129>>, <<195,161>>, false, nfd).

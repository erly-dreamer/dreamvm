%% compiled_magic_ref_test: N5 magic-reference conformance for the
%% re:compile/1 and binary:compile_pattern/1 compiled objects.
%%
%% OTP 29 (N5 in ADR 0013) returns compiled objects that CARRY magic
%% references (is_reference/1-true), but the compiled object itself is a TUPLE:
%%
%%   re:compile(P)            -> {ok, {re_pattern, NSub, Unicode, _, MagicRef}}
%%                               is_reference(MP)          =:= false
%%                               is_reference(element(5,MP)) =:= true
%%   binary:compile_pattern/1 -> {bm, MagicRef} | {ac, MagicRef}
%%                               is_reference(CP)          =:= false
%%                               is_reference(element(2,CP)) =:= true
%%   ets:match_spec_compile/1 -> MagicRef (the ref itself)
%%                               is_reference(MS)          =:= true
%%
%% Every assertion below was probed against OTP 29.0.1 (mise-pinned); the
%% concrete consumer results (re:run / binary:match / match_spec_run) are the
%% literal OTP outputs. run/0 returns `pass` on success; a divergence crashes
%% with a badmatch.
%%
%% Differential oracle: OTP 29.0.1 (mise-pinned).
-module(compiled_magic_ref_test).
-export([run/0]).

run() ->
    ok = check_re(),
    ok = check_binary(),
    ok = check_ets(),
    pass.

%% --- re:compile/1 returns {ok, {re_pattern, ..., MagicRef}} ----------------
check_re() ->
    {ok, MP} = re:compile("a(.)b"),
    %% The MP is a 5-tuple, NOT itself a reference.
    false = is_reference(MP),
    true = is_tuple(MP),
    5 = tuple_size(MP),
    re_pattern = element(1, MP),
    1 = element(2, MP),          %% one capture subpattern
    0 = element(3, MP),          %% not unicode
    %% Element 5 is the MAGIC reference.
    true = is_reference(element(5, MP)),
    %% The compiled MP still drives re:run with OTP's exact result.
    {match, [{0, 3}, {1, 1}]} = re:run(<<"axb">>, MP),

    %% A unicode compile flips the 3rd field to 1.
    {ok, MPU} = re:compile("x", [unicode]),
    1 = element(3, MPU),
    true = is_reference(element(5, MPU)),
    ok.

%% --- binary:compile_pattern/1 returns {bm|ac, MagicRef} --------------------
check_binary() ->
    %% Single pattern -> {bm, MagicRef}.
    CP1 = binary:compile_pattern(<<"bar">>),
    false = is_reference(CP1),
    bm = element(1, CP1),
    true = is_reference(element(2, CP1)),
    {1, 3} = binary:match(<<"zbarz">>, CP1),

    %% Multi pattern -> {ac, MagicRef}.
    CP2 = binary:compile_pattern([<<"foo">>, <<"bar">>]),
    ac = element(1, CP2),
    true = is_reference(element(2, CP2)),
    {2, 3} = binary:match(<<"xxbarxx">>, CP2),
    [{0, 3}, {4, 3}] = binary:matches(<<"fooxbar">>, CP2),

    %% split/replace also consume a compiled pattern.
    Comma = binary:compile_pattern(<<",">>),
    [<<"a">>, <<"b">>, <<"c">>] = binary:split(<<"a,b,c">>, Comma, [global]),
    <<"a-b">> = binary:replace(<<"a,b">>, Comma, <<"-">>),
    ok.

%% --- ets:match_spec_compile/1 returns the MagicRef itself ------------------
check_ets() ->
    MS = ets:match_spec_compile([{{'$1'}, [], ['$1']}]),
    true = is_reference(MS),
    true = ets:is_compiled_ms(MS),
    false = ets:is_compiled_ms(not_a_compiled_ms),
    [1, 2] = ets:match_spec_run([{1}, {2}], MS),
    ok.

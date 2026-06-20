%% eunit framework differential driver.
%%
%% Runs the eunit test framework as OTP bytecode under DREAM and self-asserts
%% the observable contract against the OTP 29.0.1 oracle:
%%
%%   1. eunit:test/2 over an all-passing generator returns `ok`.
%%   2. eunit:test/2 over a list containing a failure returns `error`.
%%   3. The ?assert* macros raise the exact OTP-shaped error terms
%%      ({assertEqual, [...]}, {assert, [...]}, {assertMatch, [...]},
%%       {assertException, [...]}) -- the property lists CI tooling parses.
%%   4. Fixtures (`{setup,...}`, `{foreach,...}`) thread their setup value and
%%      run cleanup; generators ({generator,Fun}, `_test`-style lists) execute.
%%
%% The assertion-shape oracle was captured from OTP 29.0.1:
%%
%%   ?assertEqual(1,2)  -> error:{assertEqual,
%%     [{module,M},{line,L},{expression,"2"},{expected,1},{value,2}]}
%%   ?assert(false)     -> error:{assert,
%%     [{module,M},{line,L},{expression,"false"},{expected,true},{value,false}]}
%%   ?assertMatch({ok,_}, error) -> error:{assertMatch,
%%     [{module,M},{line,L},{expression,"error"},{pattern,"{ ok , _ }"},{value,error}]}
%%   ?assertError(badarith, ok)  -> error:{assertException,
%%     [..,{pattern,"{ error , badarith , [...] }"},{unexpected_success,ok}]}
%%
%% This driver checks the structural keys (the property names + the
%% module/expected/value payloads), not the source-text {expression,_} string
%% (which depends on the compiler's pretty-printer and is not load-bearing for
%% CI machine parsing).  When DREAM diverges on a key the driver crashes with a
%% descriptive atom naming the failing surface; the Rust harness reports it.
%%
%% OTP source citations:
%%   lib/eunit/include/eunit.hrl       -- ?assert* macro expansions
%%   lib/eunit/src/eunit.erl:test/2    -- ok | error return
%%   lib/eunit/src/eunit_proc.erl      -- test process / timeout substrate
%%   lib/eunit/src/eunit_test.erl      -- run_testfun / mf_wrapper
-module(eunit_framework_driver).

-include_lib("eunit/include/eunit.hrl").

-export([run/0]).

%% Generators / fixtures exercised by run/0.  Exported so eunit can call them
%% by {M,F} reference and so they survive any dead-code elimination.
-export([all_pass_gen/0, with_fail_gen/0, setup_fixture/0, foreach_fixture/0]).

run() ->
    ok = check_result_counts(),
    ok = check_assert_shapes(),
    ok = check_fixtures_execute(),
    ok.

%% ------------------------------------------------------------------------
%% 1 + 2: eunit:test/2 result contract (ok vs error).
%% ------------------------------------------------------------------------

check_result_counts() ->
    %% All-passing generator -> ok.
    case eunit:test({generator, fun ?MODULE:all_pass_gen/0}, [{verbose, false}]) of
        ok -> ok;
        Other1 -> error({all_pass_expected_ok, Other1})
    end,
    %% Generator with one failing case -> error.
    case eunit:test({generator, fun ?MODULE:with_fail_gen/0}, [{verbose, false}]) of
        error -> ok;
        Other2 -> error({with_fail_expected_error, Other2})
    end,
    ok.

all_pass_gen() ->
    [
        ?_assertEqual(2, 1 + 1),
        ?_assert(true),
        ?_assertMatch({ok, _}, {ok, 5}),
        {"named case", ?_assertEqual(6, 2 * 3)}
    ].

with_fail_gen() ->
    Two = id(2),
    [
        ?_assertEqual(2, 1 + 1),
        %% This one fails: 2 =/= 9.  `id/1` keeps the value opaque to the
        %% compiler's constant folder so it does not warn at compile time.
        ?_assertEqual(9, Two)
    ].

%% Identity barrier: prevents compile-time constant folding so intentionally
%% failing assertions do not raise spurious "clause cannot match" warnings.
id(X) -> X.

%% ------------------------------------------------------------------------
%% 3: assertion-failure term shapes.
%% ------------------------------------------------------------------------

check_assert_shapes() ->
    %% ?assertEqual
    EqInfo = catch_assert(fun() -> ?assertEqual(1, id(2)) end, assertEqual),
    assertEqual = kv(class_tag, EqInfo),
    1 = kv(expected, EqInfo),
    2 = kv(value, EqInfo),
    true = is_integer(kv(line, EqInfo)),
    ?MODULE = kv(module, EqInfo),

    %% ?assert
    AInfo = catch_assert(fun() -> ?assert(false) end, assert),
    assert = kv(class_tag, AInfo),
    true = kv(expected, AInfo),
    false = kv(value, AInfo),

    %% ?assertMatch
    MInfo = catch_assert(fun() -> ?assertMatch({ok, _}, error) end, assertMatch),
    assertMatch = kv(class_tag, MInfo),
    error = kv(value, MInfo),
    %% pattern is a source-text string; just require it is present + a string.
    true = is_list(kv(pattern, MInfo)),

    %% ?assertError -- success path raises {assertException, ...} with
    %% {unexpected_success, ok}.
    ErrInfo = catch_assert(fun() -> ?assertError(badarith, ok) end, assertException),
    assertException = kv(class_tag, ErrInfo),
    ok = kv(unexpected_success, ErrInfo),

    %% ?assertThrow -- same family.
    ThrInfo = catch_assert(fun() -> ?assertThrow(foo, ok) end, assertException),
    assertException = kv(class_tag, ThrInfo),
    ok = kv(unexpected_success, ThrInfo),

    %% ?assertException -- a real throw that does NOT match the expected
    %% class/pattern still raises {assertException, ...}.
    ExcInfo = catch_assert(
        fun() -> ?assertException(error, badarith, throw(other)) end, assertException
    ),
    assertException = kv(class_tag, ExcInfo),

    %% Positive: a matching ?assertError must NOT raise.
    Zero = id(0),
    ok = ?assertError(badarith, 1 / Zero),
    ok.

%% Run F, expecting it to raise error:{Tag, InfoList}.  Returns the InfoList
%% with the leading tag spliced in under the key `class_tag` so the caller can
%% assert on it uniformly.  Crashes loudly if no exception or the wrong shape.
catch_assert(F, ExpectedTag) ->
    try F() of
        V -> error({expected_assertion_exception, ExpectedTag, got_value, V})
    catch
        error:{Tag, Info} when is_list(Info) ->
            case Tag of
                ExpectedTag -> [{class_tag, Tag} | Info];
                _ -> error({wrong_assertion_tag, expected, ExpectedTag, got, Tag, Info})
            end;
        C:E ->
            error({unexpected_exception_class, C, E})
    end.

%% Look up Key in a {Key,Value} proplist; crash naming the missing key.
kv(Key, List) ->
    case lists:keyfind(Key, 1, List) of
        {Key, Value} -> Value;
        false -> error({missing_assertion_key, Key, List})
    end.

%% ------------------------------------------------------------------------
%% 4: fixtures + generators execute and thread state.
%% ------------------------------------------------------------------------

check_fixtures_execute() ->
    %% {setup, Setup, Cleanup, Instantiator}: Setup result threads into the
    %% instantiator; cleanup runs.  A passing setup fixture -> ok.
    case eunit:test({generator, fun ?MODULE:setup_fixture/0}, [{verbose, false}]) of
        ok -> ok;
        S -> error({setup_fixture_expected_ok, S})
    end,
    %% {foreach, ...}: each test runs with its own setup/cleanup.
    case eunit:test({generator, fun ?MODULE:foreach_fixture/0}, [{verbose, false}]) of
        ok -> ok;
        FE -> error({foreach_fixture_expected_ok, FE})
    end,
    ok.

setup_fixture() ->
    {setup,
        fun() -> 42 end,
        fun(_V) -> ok end,
        fun(V) ->
            [
                ?_assertEqual(42, V),
                ?_assert(is_integer(V))
            ]
        end}.

foreach_fixture() ->
    {foreach,
        fun() -> {self(), make_ref()} end,
        fun(_State) -> ok end,
        [
            fun({P, _R}) -> ?_assert(is_pid(P)) end,
            fun({_P, R}) -> ?_assert(is_reference(R)) end
        ]}.

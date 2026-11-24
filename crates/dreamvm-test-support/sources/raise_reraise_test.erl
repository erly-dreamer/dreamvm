%% `erlang:raise(error, undef, Stack)` must
%% re-raise the caller-supplied Stack VERBATIM -- not truncate it.
%% `rebar_core:do/2` catches `error:undef:Stack` and re-raises with
%% `erlang:raise(error, undef, Stack)`; a truncating raise/3 would lose the
%% inner frames (the origin) from any crashdump.
%%
%% `capture/0` runs a deep compiled call chain that raises, captures the
%% auto-generated stacktrace via `catch error:_:S`. `reraise_equal/0` then
%% re-raises that captured stack with raise/3 and catches it again; the
%% round-trip must be byte-identical (`S2 =:= Stack`). `top_two/0` pins the
%% two deterministic head frames (the raising frame `c/0` + the `try` frame
%% `capture/0`); the tail calls deep/a/b are correctly elided by both VMs.
%%
%% OTP 29.0.1 oracle (verified live):
%%   reraise_equal/0 -> true
%%   top_two/0       -> [{raise_reraise_test, c, 0},
%%                       {raise_reraise_test, capture, 0}]
-module(raise_reraise_test).
-export([reraise_equal/0, top_two/0, selected_raise_contract/0]).

%% Pinned erlc lowers this wrapper to call_ext_only erlang:raise/3, so the
%% ordinary registered BIF is exercised instead of the raw_raise opcode.
ordinary_raise(Class, Reason, Stack) ->
    erlang:apply(erlang, raise, [Class, Reason, Stack]).

selected_raise_contract() ->
    Legacy = [{raise_reraise_test, legacy, 1}],
    LegacyFun = [{fun erlang:length/1, [argument]}],
    Modern = [{raise_reraise_test, modern, 1, []}],
    [
     {legacy, catch_supplied(Legacy)},
     {legacy_fun_shape, legacy_fun_shape(catch_supplied(LegacyFun))},
     {modern, catch_supplied(Modern)},
     {empty, catch_supplied([])},
     {invalid_class, ordinary_raise(other, reason, [])},
     {invalid_frame, ordinary_raise(error, reason, [bad_frame])},
     {improper_trace, ordinary_raise(error, reason, [{m, f, 0} | tail])}
    ].

legacy_fun_shape([{Fun, Args, Location}]) when is_function(Fun) ->
    {Args, Location}.

catch_supplied(Stack) ->
    try ordinary_raise(error, supplied_reason, Stack)
    catch error:supplied_reason:Trace -> Trace
    end.

reraise_equal() ->
    Stack = capture(),
    try erlang:raise(error, undef, Stack)
    catch error:undef:S2 -> S2 =:= Stack
    end.

%% Strip the {file,line} location slot so the result is robust to line
%% shifts, keeping only the {M, F, A} head of each of the two real frames.
top_two() ->
    [{M1, F1, A1, _}, {M2, F2, A2, _} | _] = capture(),
    [{M1, F1, A1}, {M2, F2, A2}].

capture() ->
    try deep() catch error:_:S -> S end.

deep() -> a().
a() -> b().
b() -> c().
c() -> error(boom).

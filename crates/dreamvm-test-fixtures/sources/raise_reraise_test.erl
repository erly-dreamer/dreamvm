%% GAP-R2 second-defect probe: `erlang:raise(error, undef, Stack)` must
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
-export([reraise_equal/0, top_two/0]).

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

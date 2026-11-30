%% Step-3 regression: a higher-order BIF (`ets:foldl/3`) tail-called as a
%% process's ENTIRE body, leaving an empty/sentinel caller stack with no real
%% frame to resume into.
%%
%% `whole_body/1` is the FAILING-class shape: the fold is the last (tail)
%% expression of the entry function, so when the HO BIF traps for closure
%% dispatch the only frame below its `APPLY_FUN_RETURN_SENTINEL` is another
%% sentinel (the process entry). That routes through `ho_tail_apply_fun_call`'s
%% `caller_is_sentinel` branch -> `APPLY_FUN_TAIL_RETURN`: the fold must RUN to
%% completion and its result propagate to process exit, rather than faulting
%% `UnsupportedInstruction`. Before the Step-3 fix the BIF / NIF-intercept
%% `ApplyFunCall` tail arms faulted on exactly this empty-stack / sentinel-caller
%% case; routing them through the shared `ho_tail_apply_fun_call` helper closes
%% the gap. No existing test exercised the `caller_is_sentinel` branch.
%%
%% `via_caller/1` runs the IDENTICAL fold from a NON-tail caller frame (a real
%% return target below the sentinel, the `len=2` branch the ETS GAP-14 test
%% already covers): it always worked and guards the fix from over-reach.
%%
%% This fixture is committed pre-compiled against the mise.toml-pinned OTP
%% (29.0.1) and lives inside the interp test crate -- it is NOT a shared
%% `dreamvm-test-support` fixture, so it carries no `.provenance.toml` row and
%% is untouched by `cargo xtask gen-fixtures`.
%%
%% OTP 29.0.1 oracle (verified live):
%%   whole_body(5)  -> 150   (10+20+30+40+50)
%%   via_caller(5)  -> 150
-module(top_level_tail_ho_bif).
-export([whole_body/1, via_caller/1]).

%% The HO BIF is the ENTIRE tail body: fold-as-process-body, empty caller stack.
whole_body(N) ->
    T = ets:new(t, [ordered_set]),
    fill(T, N),
    ets:foldl(fun({_K, V}, Acc) -> Acc + V end, 0, T).

%% Control: the identical fold reached with a real caller frame below it.
via_caller(N) ->
    R = whole_body(N),
    R + 0.

fill(_T, 0) -> ok;
fill(T, N) ->
    ets:insert(T, {N, N * 10}),
    fill(T, N - 1).

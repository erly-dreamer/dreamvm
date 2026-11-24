%% Regression fixture for the tail-HO-BIF cross-module closure dispatch bug.
%%
%% The CALLEE half. `min_clock/2` is the verbatim shape of
%% `Phoenix.Tracker.Clock.lowerbound/2`: build a closure HERE (its
%% `closure.module` is THIS module) and TAIL-call it into a higher-order
%% BIF (`maps:merge_with/3`, lowered to `call_ext_only`).
%%
%% The bug: when the HO BIF is reached via a tail call, the dispatcher's
%% `ho_tail_apply_fun_call` restored `cur_module` to the CALLER's module,
%% and the generic `Err(e)` arm in `Dispatcher::run` then clobbered the
%% `dispatch_module` that `setup_closure_entry` had set to THIS module --
%% so the closure body resumed against the caller's instruction stream
%% (out-of-range ip / wrong function). Invoking `min_clock/2` from a
%% DIFFERENT module (`cross_module_ho_fun_caller`) is what triggers it.
-module(cross_module_ho_fun_callee).
-export([min_clock/2]).

min_clock(C1, C2) ->
    maps:merge_with(fun(_K, V1, V2) -> min(V1, V2) end, C1, C2).

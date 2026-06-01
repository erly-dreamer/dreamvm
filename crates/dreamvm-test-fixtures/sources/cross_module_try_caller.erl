%% Fixture for the iter-11 cross-module try-catch reproduction (caller half).
%%
%% Wraps an `apply/3` of `cross_module_try_callee:F/0` in a try-catch and
%% returns the catch outcome. The probe asserts that each of the three
%% classes (error / throw / exit) AND a downstream case_clause error
%% propagate back to this catch -- matching OTP's apply-exception
%% semantics.
-module(cross_module_try_caller).
-export([
    catch_apply_error/0,
    catch_apply_throw/0,
    catch_apply_exit/0,
    catch_apply_case_clause/0,
    catch_apply_nested_throw_only/0,
    catch_call_nested_throw_only/0
]).

catch_apply_error() ->
    try
        apply(cross_module_try_callee, raise_error, [])
    catch
        C:R:_ -> {caught, C, R}
    end.

catch_apply_throw() ->
    try
        apply(cross_module_try_callee, raise_throw, [])
    catch
        C:R:_ -> {caught, C, R}
    end.

catch_apply_exit() ->
    try
        apply(cross_module_try_callee, raise_exit, [])
    catch
        C:R:_ -> {caught, C, R}
    end.

catch_apply_case_clause() ->
    try
        apply(cross_module_try_callee, raise_case_clause, [])
    catch
        C:R:_ -> {caught, C, R}
    end.

%% Mirrors the iter-11 boot chain exactly: the apply'd callee has its OWN
%% try-catch matching only `throw:R`, the inner body raises `error:
%% case_clause`. Inner try doesn't match -> error escapes -> our outer
%% catch should fire with `error:case_clause`.
catch_apply_nested_throw_only() ->
    try
        apply(cross_module_try_callee, raise_through_throw_only_try, [])
    catch
        C:R:_ -> {caught, C, R}
    end.

%% Local-call control for the nested case: same callee function, but
%% invoked via a regular cross-module call (`Mod:Fun()`) rather than
%% `apply/3`. If this passes while `catch_apply_nested_throw_only` fails,
%% the bug is in the apply/3 + class-mismatch interaction; if both fail,
%% it's class-mismatch re-raise across ANY cross-module boundary.
catch_call_nested_throw_only() ->
    try
        cross_module_try_callee:raise_through_throw_only_try()
    catch
        C:R:_ -> {caught, C, R}
    end.

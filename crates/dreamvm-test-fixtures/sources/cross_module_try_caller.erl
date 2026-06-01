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
    catch_apply_case_clause/0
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

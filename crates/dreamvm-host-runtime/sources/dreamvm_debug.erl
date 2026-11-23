%% Companion stub module for `dreamvm_debug` kernel BIFs.
-module(dreamvm_debug).
-export([
    shadow_stack/1,
    shadow_stack/2,
    arm_break/2,
    breakpoint/3,
    breakpoints/1,
    freeze/2,
    freeze/3,
    thaw/1,
    guardrails/0
]).

shadow_stack(_Target) -> erlang:nif_error(undef).
shadow_stack(_Target, _Opts) -> erlang:nif_error(undef).
arm_break(_Target, _Enable) -> erlang:nif_error(undef).
breakpoint(_Module, _Line, _Enable) -> erlang:nif_error(undef).
breakpoints(_Module) -> erlang:nif_error(undef).
freeze(_Target, _Scope) -> erlang:nif_error(undef).
freeze(_Target, _Scope, _LeaseMs) -> erlang:nif_error(undef).
thaw(_LeaseId) -> erlang:nif_error(undef).
guardrails() -> erlang:nif_error(undef).

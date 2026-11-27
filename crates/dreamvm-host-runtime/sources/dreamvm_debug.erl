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
    guardrails/0,
    arm_lineage/2,
    lineage/1,
    arm_context/1,
    arm_context/2,
    context_info/1,
    incident_info/1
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
arm_lineage(_Target, _Enable) -> erlang:nif_error(undef).
lineage(_Target) -> erlang:nif_error(undef).
arm_context(_Metadata) -> erlang:nif_error(undef).
arm_context(_TargetOrRule, _Metadata) -> erlang:nif_error(undef).
context_info(_Target) -> erlang:nif_error(undef).
incident_info(_IncidentId) -> erlang:nif_error(undef).

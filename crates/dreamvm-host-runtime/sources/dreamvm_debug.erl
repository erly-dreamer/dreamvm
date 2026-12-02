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
    arm_context/2
]).

-spec shadow_stack(pid() | atom()) -> term().
shadow_stack(_Target) -> erlang:nif_error(undef).

-spec shadow_stack(pid() | atom(), boolean() | map()) -> term().
shadow_stack(_Target, _Opts) -> erlang:nif_error(undef).

-spec arm_break(pid(), boolean()) -> term().
arm_break(_Target, _Enable) -> erlang:nif_error(undef).

-spec breakpoint(module(), pos_integer(), boolean()) -> term().
breakpoint(_Module, _Line, _Enable) -> erlang:nif_error(undef).

-spec breakpoints(module()) -> term().
breakpoints(_Module) -> erlang:nif_error(undef).

-spec freeze(pid() | atom(), process | tree | node) -> term().
freeze(_Target, _Scope) -> erlang:nif_error(undef).

-spec freeze(pid() | atom(), process | tree | node, pos_integer()) -> term().
freeze(_Target, _Scope, _LeaseMs) -> erlang:nif_error(undef).

-spec thaw(term()) -> term().
thaw(_LeaseId) -> erlang:nif_error(undef).

-spec guardrails() -> term().
guardrails() -> erlang:nif_error(undef).

-spec arm_lineage(pid() | atom(), boolean()) -> term().
arm_lineage(_Target, _Enable) -> erlang:nif_error(undef).

-spec lineage(pid() | atom()) -> term().
lineage(_Target) -> erlang:nif_error(undef).

-spec arm_context(term(), term()) -> term().
arm_context(_TargetOrRule, _Metadata) -> erlang:nif_error(undef).

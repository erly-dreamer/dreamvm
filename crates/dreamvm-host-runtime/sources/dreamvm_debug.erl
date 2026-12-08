-module(dreamvm_debug).
-moduledoc """
Debug instrumentation for DREAM VM processes: shadow stacks, breakpoints,
freeze/thaw, causal lineage, and context tagging.
""".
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

-doc "Returns the shadow stack for `Target` with defaults.".
-spec shadow_stack(pid() | atom()) -> term().
shadow_stack(_Target) -> erlang:nif_error(undef).

-doc "Returns the shadow stack for `Target` with `Opts` controlling depth and format.".
-spec shadow_stack(pid() | atom(), boolean() | map()) -> term().
shadow_stack(_Target, _Opts) -> erlang:nif_error(undef).

-doc "Arms or disarms break-on-entry tracing for `Target`.".
-spec arm_break(pid(), boolean()) -> term().
arm_break(_Target, _Enable) -> erlang:nif_error(undef).

-doc "Toggles a breakpoint at `Module`:`Line`.".
-spec breakpoint(module(), pos_integer(), boolean()) -> term().
breakpoint(_Module, _Line, _Enable) -> erlang:nif_error(undef).

-doc "Lists active breakpoints for `Module`.".
-spec breakpoints(module()) -> term().
breakpoints(_Module) -> erlang:nif_error(undef).

-doc "Freezes `Target` within `Scope` with default lease duration.".
-spec freeze(pid() | atom(), process | tree | node) -> term().
freeze(_Target, _Scope) -> erlang:nif_error(undef).

-doc "Freezes `Target` within `Scope` for up to `LeaseMs` milliseconds.".
-spec freeze(pid() | atom(), process | tree | node, pos_integer()) -> term().
freeze(_Target, _Scope, _LeaseMs) -> erlang:nif_error(undef).

-doc "Releases a frozen process or subtree by `LeaseId`.".
-spec thaw(term()) -> term().
thaw(_LeaseId) -> erlang:nif_error(undef).

-doc "Returns currently active debug guardrail limits.".
-spec guardrails() -> term().
guardrails() -> erlang:nif_error(undef).

-doc "Arms or disarms causal lineage tracing for `Target`.".
-spec arm_lineage(pid() | atom(), boolean()) -> term().
arm_lineage(_Target, _Enable) -> erlang:nif_error(undef).

-doc "Returns the recorded causal lineage for `Target`.".
-spec lineage(pid() | atom()) -> term().
lineage(_Target) -> erlang:nif_error(undef).

-doc "Attaches debug context metadata to `TargetOrRule`.".
-spec arm_context(term(), term()) -> term().
arm_context(_TargetOrRule, _Metadata) -> erlang:nif_error(undef).

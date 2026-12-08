-module(dreamvm).
-moduledoc """
Node-wide read-only diagnostics and request-context interface for a DREAM VM.

Every export is supplied by the VM runtime.  Calling any function before the
VM has started raises `undef`.
""".
-export([build_info/0,
         code_info/0, code_info/1,
         blocking_pool_info/0,
         compat_report/0,
         snapshot/1,
         incident_info/1,
         context/1,
         context_info/1,
         top/0, top/1]).

-doc "Returns DREAM runtime build metadata (version, features, profile).".
-spec build_info() -> map().
build_info() ->
    erlang:nif_error(undef).

-doc "Returns loaded code and JIT compilation metadata for all modules.".
-spec code_info() -> map().
code_info() ->
    erlang:nif_error(undef).

-doc "Returns code metadata for `Target`, or `undefined` if not loaded.".
-spec code_info(module()) -> map() | undefined.
code_info(_Target) ->
    erlang:nif_error(undef).

-doc "Returns blocking pool queue depth and worker statistics.".
-spec blocking_pool_info() -> map().
blocking_pool_info() ->
    erlang:nif_error(undef).

-doc "Returns a compatibility report summarizing OTP surface support.".
-spec compat_report() -> map().
compat_report() ->
    erlang:nif_error(undef).

-doc "Captures a runtime snapshot according to `Opts`.".
-spec snapshot(map() | term()) -> term().
snapshot(_Opts) ->
    erlang:nif_error(undef).

-doc "Returns incident diagnostics for `IncidentId`.".
-spec incident_info(term()) -> term().
incident_info(_IncidentId) ->
    erlang:nif_error(undef).

-doc "Tags the calling process's causal request context with `Metadata`.".
-spec context(term()) -> term().
context(_Metadata) ->
    erlang:nif_error(undef).

-doc "Returns causal request-context metadata for `Target` (`self`, a pid, `all`, or a context id).".
-spec context_info(self | pid() | all | pos_integer()) -> term().
context_info(_Target) ->
    erlang:nif_error(undef).

-doc "Returns a live snapshot of top processes and allocator stripes with defaults.".
-spec top() -> map().
top() ->
    erlang:nif_error(undef).

-doc "Returns a live snapshot of top processes and allocator stripes with `Opts`.".
-spec top(map()) -> map().
top(_Opts) ->
    erlang:nif_error(undef).

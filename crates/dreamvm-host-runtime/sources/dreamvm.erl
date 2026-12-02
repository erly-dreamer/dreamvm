%% `dreamvm`: DREAM's node-wide read-only diagnostics and request-context
%% extension namespace.
%%
%% Every export below is supplied by the VM, as OTP's `erlang` module supplies
%% its BIFs: each has a stub so the module's export table, `module_info(exports)`
%% and `erlang:function_exported/3` list every callable function, and the VM's
%% implementation replaces the stub.
-module(dreamvm).
-export([build_info/0,
         code_info/0, code_info/1,
         blocking_pool_info/0,
         compat_report/0,
         snapshot/1,
         incident_info/1,
         context/1,
         context_info/1,
         top/0, top/1]).

-spec build_info() -> map().
build_info() ->
    erlang:nif_error(undef).

-spec code_info() -> map().
code_info() ->
    erlang:nif_error(undef).

-spec code_info(module()) -> map() | undefined.
code_info(_Target) ->
    erlang:nif_error(undef).

-spec blocking_pool_info() -> map().
blocking_pool_info() ->
    erlang:nif_error(undef).

-spec compat_report() -> map().
compat_report() ->
    erlang:nif_error(undef).

-spec snapshot(map() | term()) -> term().
snapshot(_Opts) ->
    erlang:nif_error(undef).

-spec incident_info(term()) -> term().
incident_info(_IncidentId) ->
    erlang:nif_error(undef).

-spec context(term()) -> term().
context(_Metadata) ->
    erlang:nif_error(undef).

-spec context_info(self | pid() | all | pos_integer()) -> term().
context_info(_Target) ->
    erlang:nif_error(undef).

-spec top() -> map().
top() ->
    erlang:nif_error(undef).

-spec top(map()) -> map().
top(_Opts) ->
    erlang:nif_error(undef).

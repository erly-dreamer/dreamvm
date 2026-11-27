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
         resource_info/0, resource_info/1,
         blocking_pool_info/0,
         compat_report/0,
         snapshot/1,
         incident_info/1,
         context/1,
         context_info/1,
         top/0, top/1]).

build_info() ->
    erlang:nif_error(undefined).

code_info() ->
    erlang:nif_error(undefined).

code_info(_Target) ->
    erlang:nif_error(undefined).

resource_info() ->
    erlang:nif_error(undefined).

resource_info(_Label) ->
    erlang:nif_error(undefined).

blocking_pool_info() ->
    erlang:nif_error(undefined).

compat_report() ->
    erlang:nif_error(undefined).

snapshot(_Opts) ->
    erlang:nif_error(undefined).

incident_info(_IncidentId) ->
    erlang:nif_error(undefined).

context(_Metadata) ->
    erlang:nif_error(undefined).

context_info(_Target) ->
    erlang:nif_error(undefined).

top() ->
    erlang:nif_error(undefined).

top(_Opts) ->
    erlang:nif_error(undefined).

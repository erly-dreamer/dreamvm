%% `dreamvm`: DREAM's extension namespace.
%%
%% `spawn_native/2,3` is Erlang code here. The other exports are supplied by the
%% VM, as OTP's `erlang` module supplies its BIFs: each has a stub below so the
%% module's export table, `module_info(exports)` and `erlang:function_exported/3`
%% list every callable function, and the VM's implementation replaces the stub.
%%
%% `dreamvm:spawn_native/2,3`: start a Rust child by its type atom.
%%
%% `'__dreamvm_host':start_native_child/6` answers at once when it can. A
%% registered Rust service is prepared and initialized on a host thread, which
%% replies `{Ref, Result}`; only this process waits, never its scheduler.
%% Raising here keeps `dreamvm:spawn_native(...)` as the top stack frame.
%%
%% The child starts as `proc_lib:start_link/3` starts one: with this process's
%% group leader, and with `'$ancestors'` naming this process first.
-module(dreamvm).
-export([spawn_native/2, spawn_native/3]).
-export([build_info/0,
         code_info/0, code_info/1,
         resource_info/0, resource_info/1,
         blocking_pool_info/0,
         compat_report/0,
         native_info/0, native_info/1,
         snapshot/1,
         incident_info/1,
         top/0, top/1]).

spawn_native(Type, Arguments) ->
    case start(Type, Arguments, Type) of
        {raise, Reason} -> erlang:error(Reason, [Type, Arguments]);
        Result -> Result
    end.

spawn_native(Type, Arguments, Name) ->
    case start(Type, Arguments, Name) of
        {raise, Reason} -> erlang:error(Reason, [Type, Arguments, Name]);
        Result -> Result
    end.

start(Type, Arguments, Name) when is_atom(Type), is_atom(Name) ->
    Ref = erlang:make_ref(),
    case '__dreamvm_host':start_native_child(Ref, Type, Arguments, Name,
                                             group_leader(), ancestors()) of
        pending ->
            receive
                {Ref, Result} -> Result
            end;
        Result ->
            Result
    end;
start(_, _, _) ->
    {raise, badarg}.

%% proc_lib's `[get_my_name() | get_ancestors()]`.
ancestors() ->
    Parent = case process_info(self(), registered_name) of
        {registered_name, Registered} -> Registered;
        _ -> self()
    end,
    case get('$ancestors') of
        Ancestors when is_list(Ancestors) -> [Parent | Ancestors];
        _ -> [Parent]
    end.

%% The VM supplies the implementation of each function below.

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

native_info() ->
    erlang:nif_error(undefined).

native_info(_PidOrContinuation) ->
    erlang:nif_error(undefined).

snapshot(_Opts) ->
    erlang:nif_error(undefined).

incident_info(_IncidentId) ->
    erlang:nif_error(undefined).

top() ->
    erlang:nif_error(undefined).

top(_Opts) ->
    erlang:nif_error(undefined).

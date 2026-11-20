%% `dreamvm:spawn_native/2,3`: start a Rust child by its type atom.
%%
%% `'__dreamvm_host':start_native_child/4` answers at once when it can. A
%% registered Rust service is prepared and initialized on a host thread, which
%% replies `{Ref, Result}`; only this process waits, never its scheduler.
%% Raising here keeps `dreamvm:spawn_native(...)` as the top stack frame.
-module(dreamvm).
-export([spawn_native/2, spawn_native/3]).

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
    case '__dreamvm_host':start_native_child(Ref, Type, Arguments, Name) of
        pending ->
            receive
                {Ref, Result} -> Result
            end;
        Result ->
            Result
    end;
start(_, _, _) ->
    {raise, badarg}.

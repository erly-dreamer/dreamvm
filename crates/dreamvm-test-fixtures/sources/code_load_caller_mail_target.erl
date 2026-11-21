%% Loaded by code_load_caller_mail. Its on_load function mails the loading
%% process and fails or succeeds as that process asked. Before succeeding, it
%% has a caller call answer/0 while on_load still runs, and mails that caller.
-module(code_load_caller_mail_target).
-export([answer/0]).
-on_load(init/0).

init() ->
    {Loader, Attempt, Caller} = persistent_term:get(?MODULE),
    Loader ! {on_load_ran, Attempt},
    case Attempt of
        ok ->
            Caller ! go,
            receive after 50 -> ok end,
            Caller ! mail,
            receive after 50 -> ok end;
        fail ->
            ok
    end,
    Attempt.

answer() ->
    answered.

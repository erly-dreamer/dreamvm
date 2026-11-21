%% Loaded by code_load_caller_mail: its on_load function mails the loading
%% process and fails or succeeds as that process asked.
-module(code_load_caller_mail_target).
-on_load(init/0).

init() ->
    {Caller, Attempt} = persistent_term:get(?MODULE),
    Caller ! {on_load_ran, Attempt},
    Attempt.

%% Differential probe: a process self-introspecting via the exact
%% `proc_lib:my_info_1/3` LIST-key call -- `process_info(self(), [registered_name,
%% dictionary, message_queue_len, links, trap_exit, status, messages, ...])` --
%% from inside the catch handler of its own caught error (where proc_lib's
%% crash-report builder runs before it re-raises) must see its LIVE state,
%% never `undefined`.
%%
%% A process is alive to ITSELF while running its own termination sequence; the
%% transition to the not-alive `undefined` view is for OTHER observers / once the
%% exit is committed. proc_lib's crash-report builder depends on this: if the
%% self-info came back `undefined`, `lists:keyfind(dictionary, 1, undefined)`
%% would raise and the crash report would crash, cascading child crash reports
%% and breaking supervisor restart-intensity accounting.
%%   erts/emulator/beam/erl_process.c   -- EXITING set at exit commit, not raise
%%   erts/emulator/beam/erl_bif_info.c  -- process_info_aux serves the self/running
%%   lib/stdlib/src/proc_lib.erl        -- my_info_1/3 (the keys list)
%%
%% This reproduces the my_info_1 shape WITHOUT the full gen_server/supervisor
%% stack: a worker seeds a dictionary + mailbox, raises inside its OWN
%% try/catch (the same situation proc_lib's exit_p crash report runs in: caught,
%% still alive to self), reads the my_info_1 key list, and ships back the
%% `dictionary` + `messages` values it observed.
%%
%% OTP 29.0.1 oracle (verified live, escript):
%%   probe/0 -> {[{dk, dv}], [m1, m2]}
-module(proc_info_self_my_info).
-export([probe/0]).

probe() ->
    Parent = self(),
    _ = spawn(fun() -> worker(Parent) end),
    receive
        {self_info, Dict, Msgs} -> {Dict, Msgs}
    after 5000 ->
        timeout
    end.

worker(Parent) ->
    put(dk, dv),
    self() ! m1,
    self() ! m2,
    try
        error(deliberate)
    catch
        error:deliberate ->
            %% The exact key list proc_lib:my_info_1/3 reads while building a
            %% crash report, run here inside the worker's caught-error handler
            %% (the worker sends the result and returns normally).
            Keys = [registered_name, dictionary, message_queue_len,
                    links, trap_exit, status, messages],
            PInfo = erlang:process_info(self(), Keys),
            {dictionary, Dict} = lists:keyfind(dictionary, 1, PInfo),
            {messages, Msgs} = lists:keyfind(messages, 1, PInfo),
            Parent ! {self_info, lists:sort(Dict), Msgs}
    end.

%% A process loading a module waits for code_server's reply in a receive that
%% other messages do not end (code_server:call/1). Here each module's on_load
%% function mails the loading process while it waits, then fails or succeeds.
%% Each load runs on_load once and gets its own answer: the failed load leaves
%% nothing behind that answers the next one.
-module(code_load_caller_mail).
-export([run/1, expected/0, agrees/1]).

-define(TARGET, code_load_caller_mail_target).

%% Bytes is the target module's .beam, as a binary or a list of bytes.
run(Bytes) ->
    Bin = iolist_to_binary(Bytes),
    Results = [load(Bin, Attempt) || Attempt <- [fail, ok]],
    persistent_term:erase(?TARGET),
    Results.

%% What run/1 answers on pinned OTP.
expected() ->
    [{fail, {error, on_load_failure}, [fail]}, {ok, {module, ?TARGET}, [ok]}].

agrees(Bytes) ->
    run(Bytes) =:= expected().

load(Bin, Attempt) ->
    persistent_term:put(?TARGET, {self(), Attempt}),
    Result = code:load_binary(?TARGET, atom_to_list(?TARGET) ++ ".beam", Bin),
    receive after 50 -> ok end,
    {Attempt, Result, ran()}.

ran() ->
    receive {on_load_ran, Attempt} -> [Attempt | ran()]
    after 0 -> []
    end.

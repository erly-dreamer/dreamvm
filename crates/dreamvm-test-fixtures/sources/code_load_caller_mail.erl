%% A process waiting for code_server waits in a receive that other messages do
%% not end (code_server:call/1). Here the target module's on_load function
%% mails such waiters: the loading process, and on a load that succeeds a
%% caller that calls into the target while on_load runs.
%%
%% Each load runs on_load once and gets its own answer: the failed load leaves
%% nothing behind that answers the next one. The caller resumes once, with its
%% call's result, after on_load succeeds; the mail it got meanwhile stays
%% queued, and a later receive with a timeout waits that timeout out.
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
    [{fail, {error, on_load_failure}, [fail], not_called},
     {ok, {module, ?TARGET}, [ok], {answered, true, [mail]}}].

agrees(Bytes) ->
    run(Bytes) =:= expected().

load(Bin, Attempt) ->
    Self = self(),
    Caller = spawn(fun() -> caller(Self) end),
    persistent_term:put(?TARGET, {Self, Attempt, Caller}),
    Result = code:load_binary(?TARGET, atom_to_list(?TARGET) ++ ".beam", Bin),
    receive after 50 -> ok end,
    {Attempt, Result, ran(), called(Attempt, Caller)}.

ran() ->
    receive {on_load_ran, Attempt} -> [Attempt | ran()]
    after 0 -> []
    end.

%% A failed on_load never lets the caller call.
called(fail, Caller) ->
    exit(Caller, kill),
    not_called;
called(ok, _Caller) ->
    receive {called, Called} -> Called
    after 5000 -> no_answer
    end.

caller(Loader) ->
    receive go -> ok end,
    Answer = ?TARGET:answer(),
    Before = erlang:monotonic_time(millisecond),
    receive never -> ok after 100 -> ok end,
    Waited = erlang:monotonic_time(millisecond) - Before >= 100,
    Loader ! {called, {Answer, Waited, mail()}}.

mail() ->
    receive Message -> [Message | mail()]
    after 0 -> []
    end.

%% G6 acceptance driver: a supervisor whose child CRASHES itself (autonomously,
%% via handle_continue) must reach max restart intensity and terminate with
%% reason `shutdown`.
%%
%% Unlike g4 (which kills the child with an external `exit(Pid, kill)`, a path
%% that bypasses proc_lib's crash report), the g6 child crashes ITSELF via
%% `error(deliberate)`. Each crash drives the proc_lib crash-report builder,
%% which self-introspects (`process_info(self(), [registered_name, dictionary,
%% ...])` and `process_info(self(), messages)`) WHILE the dying child runs its
%% own termination code. If that self-introspection returns `undefined` (the
%% bug -- a dying process marked not-alive to ITSELF too early), the crash
%% report crashes, the restart is NOT counted toward intensity, and the
%% supervisor never reaches `reached_max_restart_intensity`: it stays ALIVE and
%% this driver times out instead of observing the `shutdown` DOWN.
%%
%% The child crashes autonomously on every (re)start, so the driver needs no
%% trigger timing: it starts the supervisor, monitors it, and waits for the
%% intensity-exceeded `shutdown`. intensity=2, period=5: the 3rd crash within
%% the window terminates the supervisor.
%%
%% Returns `pass` when the supervisor terminates with `shutdown`.
%%
%% OTP 29.0.1 oracle (verified live, escript): run/0 -> pass.
%%
%% OTP citations:
%%   lib/stdlib/src/proc_lib.erl   my_info_1/3 -- process_info(self(), Keys)
%%   lib/stdlib/src/supervisor.erl add_restart/1, restart/2
-module(g6_crash_intensity_driver).
-export([run/0]).

run() ->
    %% start_link LINKS the supervisor to this driver; trap exits so the
    %% supervisor's `shutdown` exit arrives as a message rather than killing us.
    process_flag(trap_exit, true),
    {ok, SupPid} = g6_crash_intensity_sup:start_link(),
    Ref = erlang:monitor(process, SupPid),
    %% The child crashes itself immediately and on every restart. After the
    %% intensity limit (2 restarts / 5s) is exceeded, the supervisor terminates
    %% with reason `shutdown`.
    receive
        {'DOWN', Ref, process, SupPid, shutdown} ->
            pass;
        {'DOWN', Ref, process, SupPid, OtherReason} ->
            erlang:error({unexpected_supervisor_exit_reason, OtherReason})
    after 5000 ->
        error(supervisor_did_not_terminate)
    end.

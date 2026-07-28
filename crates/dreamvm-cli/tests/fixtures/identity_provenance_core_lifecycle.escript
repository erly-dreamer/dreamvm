#!/usr/bin/env escript
%%! -noshell
-mode(compile).

%% Focused active replay for ADR 0040's core pid/reference provenance.
%%
%% The aggregate companion fixture also covers ports and NEW_FUN_EXT, but
%% DREAM currently cannot obtain its initial port through erlang:ports/0.
%% Keep this smaller replay active so that unrelated runtime coverage cannot
%% hide regressions in the completed identity wrapper and lifecycle behavior.

main(_) ->
    spawn(fun() -> timer:sleep(15000), halt(2) end),

    {ok, _} = net_kernel:start([identity_provenance_core, shortnames]),
    FirstCreation = erlang:system_info(creation),
    Pid = self(),
    Ref = make_ref(),
    PidBytes = term_to_binary(Pid),
    RefBytes = term_to_binary(Ref),

    ExactPid = binary_to_term(PidBytes),
    ExactRef = binary_to_term(RefBytes),
    ExactActive =
        {ExactPid =:= Pid,
         erlang:is_process_alive(ExactPid),
         ExactRef =:= Ref,
         node(ExactPid) =:= node(),
         node(ExactRef) =:= node()},

    ok = net_kernel:stop(),
    ExactStopped =
        {ExactPid =:= Pid,
         ExactRef =:= Ref,
         node(ExactPid) =:= nonode@nohost,
         node(ExactRef) =:= nonode@nohost},

    StalePid = binary_to_term(PidBytes),
    StaleRef = binary_to_term(RefBytes),
    StaleStopped =
        {StalePid =/= Pid,
         StaleRef =/= Ref,
         node(StalePid) =/= nonode@nohost,
         node(StaleRef) =/= nonode@nohost},

    {ok, _} = net_kernel:start([identity_provenance_core, shortnames]),
    SecondCreation = erlang:system_info(creation),
    Restarted =
        {SecondCreation =/= FirstCreation,
         ExactPid =:= Pid,
         ExactRef =:= Ref,
         StalePid =/= Pid,
         StaleRef =/= Ref,
         node(StalePid) =:= node(Pid),
         node(StaleRef) =:= node(Ref),
         PidBytes =/= term_to_binary(Pid),
         RefBytes =/= term_to_binary(Ref)},

    ok = net_kernel:stop(),
    io:format("REPORT=~w~n", [{ExactActive, ExactStopped,
                               StaleStopped, Restarted}]),
    halt(0).

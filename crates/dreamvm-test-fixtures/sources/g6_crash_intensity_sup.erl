%% G6 acceptance fixture: supervisor whose child CRASHES itself (abnormal
%% exit), driving the full proc_lib crash-report path on every restart.
%%
%% Distinct from g4_max_restart_sup, whose driver kills the child with an
%% EXTERNAL `exit(Pid, kill)`: a `kill` is untrappable and bypasses
%% proc_lib's crash-report builder entirely, so g4 never exercises
%% `proc_lib:my_info_1/3` -> `process_info(self(), ...)`-during-termination.
%%
%% Here the child crashes itself via `error(deliberate)` inside its
%% gen_server callback. gen_server reports the crash through proc_lib, which
%% calls `process_info(self(), [registered_name, dictionary, ...])` and
%% `process_info(self(), messages)` WHILE the dying child is still running
%% its own termination code. If those return `undefined`, the crash report
%% crashes, the restart is not counted toward intensity, and the supervisor
%% never reaches `reached_max_restart_intensity`.
%%
%% intensity=2, period=5: the 3rd crash within the window must terminate the
%% supervisor with reason `shutdown` (supervisor.erl:add_restart/1).
%%
%% OTP citations:
%%   lib/stdlib/src/proc_lib.erl my_info_1/3   -- process_info(self(), Keys)
%%   lib/stdlib/src/supervisor.erl add_restart/1
-module(g6_crash_intensity_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 2, period => 5},
    ChildSpecs = [
        #{
            id       => crasher,
            start    => {g6_self_crasher, start_link, []},
            restart  => permanent,
            shutdown => 5000,
            type     => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
